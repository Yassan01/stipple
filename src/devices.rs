//! Device state shared with the UI, the commands the UI sends to device
//! threads, and the manager that finds devices and starts one thread per
//! device.

use crate::config::{Config, Settings, Value};
use crate::descriptor::{self, Descriptor, KeyPos};
use crate::hid::{self, Link, PhysDev, Waker};
use crate::via::AnalogProfile;
use hidapi::HidApi;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Kind {
    Mouse,
    Headset,
    Keyboard,
    Controller,
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bat {
    pub pct: u8,
    pub charging: bool,
    pub mv: u16,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Light {
    pub zones: Vec<String>,
    /// Effects every zone supports, by our names: Off, Static, Breathe, Cycle
    pub effects: Vec<String>,
    /// each zone's own lighting, in the order of `zones`
    pub per: Vec<ZoneLight>,
}

/// One lighting zone. Settings: `light.<n>.effect` / `.color` / `.bright`
/// for zone n (from 1); `light.effect` and the like, from older versions
/// and G HUB imports, apply to zones without their own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZoneLight {
    /// what this zone supports
    pub effects: Vec<String>,
    /// "" while Stipple hasn't set it (the device's own effect)
    pub effect: String,
    pub color: [u8; 3],
    pub bright: u8,
}

/// A game controller: what the live input test shows. Buttons go by the
/// place they sit on the pad (south, east, lb, up, home ...), so every make
/// draws the same way; the label is what that make prints on it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pad {
    /// (place, label, held)
    pub buttons: Vec<(&'static str, &'static str, bool)>,
    /// left and right stick, -1..1 each way, up and right positive
    pub sticks: [(f32, f32); 2],
    /// left and right trigger, 0..1
    pub triggers: [f32; 2],
    pub rumble: bool,
    /// the input test is reading (its page is open)
    pub live: bool,
}

/// A timer the device runs by itself, such as when its lighting goes dark or
/// when it sleeps. Setting `sleep.<id>`, in seconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timer {
    pub id: String,
    pub label: String,
    pub sub: String,
    pub secs: u32,
    /// what Stipple offers, in seconds; 0 = never
    pub choices: Vec<u32>,
}

impl Timer {
    pub fn new(id: &str, label: &str, sub: &str, secs: u32, choices: &[u32]) -> Timer {
        Timer { id: id.into(), label: label.into(), sub: sub.into(), secs, choices: choices.to_vec() }
    }

    /// The choices plus the value it has now, shortest first, never last.
    pub fn options(&self) -> Vec<u32> {
        let mut v = self.choices.clone();
        if !v.contains(&self.secs) {
            v.push(self.secs);
        }
        v.sort_by_key(|&s| if s == 0 { u32::MAX } else { s });
        v
    }
}

/// "30 s", "5 min", "1 h 30 min", "Never".
pub fn duration_text(s: u32) -> String {
    match s {
        0 => "Never".into(),
        s if s < 60 => format!("{s} s"),
        s if s < 3600 && s % 60 == 0 => format!("{} min", s / 60),
        s if s < 3600 => format!("{} min {} s", s / 60, s % 60),
        s if s % 3600 == 0 => format!("{} h", s / 3600),
        s => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mouse {
    pub min: u16,
    pub max: u16,
    pub step: u16,
    pub stages: Vec<u16>,
    pub stage: usize,
    pub rates: Vec<u16>,
    pub rate: u16,
    pub software: bool,
    pub onboard: Option<String>,
    pub buttons: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Eq {
    pub freqs: Vec<u16>,
    pub gains: Vec<i8>,
    pub min: i8,
    pub max: i8,
    pub preset: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Headset {
    pub sidetone: Option<u8>,
    pub eq: Option<Eq>,
    /// Buttons the headset hands to Stipple (HID++ G-keys): name, action.
    pub keys: Vec<(String, String)>,
    /// Some when it has such buttons; true = spoken prompts (mic muted / on,
    /// low battery warning)
    pub voice: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rgb {
    pub bright: u8,
    pub effect: u8,
    pub speed: u8,
    pub hue: u8,
    pub sat: u8,
}

#[derive(Clone, Debug, Default)]
pub struct Keyboard {
    pub layers: u8,
    pub rows: u8,
    pub cols: u8,
    pub keymap: Vec<u16>,
    pub layout: Arc<Vec<KeyPos>>,
    pub layer_names: Vec<String>,
    pub default_layer: u8,
    pub slot: u8,
    pub slots: u8,
    pub analog: Option<AnalogProfile>,
    pub rgb: Option<Rgb>,
    pub effects: Vec<String>,
    /// live key test, per layout key: travel in 1/60 mm (the firmware's
    /// unit; 240 = 4 mm), the deepest seen, and whether it counts as pressed
    pub travel: Vec<u8>,
    pub peak: Vec<u8>,
    pub down: Vec<bool>,
    /// the layout key that moved last
    pub last: Option<usize>,
}

impl Keyboard {
    pub fn kc(&self, layer: u8, row: u8, col: u8) -> u16 {
        let i = (layer as usize * self.rows as usize + row as usize) * self.cols as usize + col as usize;
        self.keymap.get(i).copied().unwrap_or(0)
    }
}

#[derive(Clone, Debug, Default)]
pub struct DevState {
    pub key: String,
    pub name: String,
    pub kind: Kind,
    pub link: String,
    pub meta: Vec<String>,
    pub vid: u16,
    pub pid: u16,
    pub protocol: String,
    pub firmware: String,
    /// bootloader, update mode and product IDs (HID++ devices)
    pub fwinfo: Option<crate::hidpp::FwInfo>,
    pub online: bool,
    /// connected and working, but Stipple can't reach its settings this way
    /// (a Keychron keyboard over its 2.4 GHz receiver); `status` says why
    pub limited: bool,
    pub status: String,
    pub battery: Option<Bat>,
    pub battery_src: String,
    pub light: Option<Light>,
    pub mouse: Option<Mouse>,
    pub headset: Option<Headset>,
    pub keyboard: Option<Keyboard>,
    pub pad: Option<Pad>,
    /// timers the device keeps by itself (lighting off, sleep)
    pub timers: Vec<Timer>,
    pub desc: Option<Arc<Descriptor>>,
    /// bumped on every publish so the UI can tell snapshots apart
    pub rev: u64,
}

pub enum Cmd {
    Set(String, Value),
    Apply(Settings),
    Input,
    Poll,
    /// The key test page is open: read live key travel for the next two
    /// seconds (the page asks again while it stays open).
    Test,
    Stop,
}

/// Devices without a protocol driver, listed under "Other devices".
#[derive(Clone, Debug)]
pub struct Plain {
    pub name: String,
    pub vid: u16,
    pub pid: u16,
    pub what: String,
    /// the USB revision (bcdDevice), the firmware version most makers use
    pub release: u16,
}

pub struct Ctx {
    pub cfg: Arc<Mutex<Config>>,
    pub reg: Arc<Registry>,
}

impl Ctx {
    pub fn publish(&self, st: &mut DevState) {
        st.rev += 1;
        self.reg.put(st.clone());
    }
    /// A device changed a setting by itself (e.g. the DPI button); remember it
    /// in the active profile.
    pub fn remember(&self, key: &str, k: &str, v: Value) {
        if let Ok(mut c) = self.cfg.lock() {
            c.active_mut().devices.entry(key.to_string()).or_default().insert(k.to_string(), v);
        }
        self.reg.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn settings(&self, key: &str) -> Settings {
        self.cfg.lock().map(|c| c.device_settings(key)).unwrap_or_default()
    }
    pub fn software_mode(&self) -> bool {
        self.cfg.lock().map(|c| c.app.software_mode).unwrap_or(true)
    }
}

pub struct Registry {
    pub devs: Mutex<Vec<DevState>>,
    pub txs: Mutex<HashMap<String, Sender<Cmd>>>,
    pub plain: Mutex<Vec<Plain>>,
    /// vendor IDs Stipple lets go of while a maker's firmware updater runs
    pub paused: Mutex<Vec<u16>>,
    /// config changed and needs saving
    pub dirty: std::sync::atomic::AtomicBool,
    notify: Box<dyn Fn() + Send + Sync>,
}

impl Registry {
    pub fn new(notify: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Registry {
            devs: Default::default(),
            txs: Default::default(),
            plain: Default::default(),
            paused: Default::default(),
            dirty: Default::default(),
            notify,
        })
    }
    pub fn put(&self, st: DevState) {
        {
            let mut d = self.devs.lock().unwrap();
            match d.iter().position(|x| x.key == st.key) {
                Some(i) => d[i] = st,
                None => d.push(st),
            }
            d.sort_by_key(|x| (x.kind as u8, x.name.clone()));
        }
        (self.notify)();
    }
    pub fn remove(&self, key: &str) {
        self.devs.lock().unwrap().retain(|d| d.key != key);
        self.txs.lock().unwrap().remove(key);
        (self.notify)();
    }
    pub fn snapshot(&self) -> Vec<DevState> {
        self.devs.lock().unwrap().clone()
    }
    pub fn send(&self, key: &str, c: Cmd) {
        if let Some(t) = self.txs.lock().unwrap().get(key) {
            let _ = t.send(c);
        }
    }
    pub fn broadcast(&self, f: impl Fn(&str) -> Option<Cmd>) {
        for (k, t) in self.txs.lock().unwrap().iter() {
            if let Some(c) = f(k) {
                let _ = t.send(c);
            }
        }
    }
}

pub enum Msg {
    Rescan,
    /// Restart every device thread (new descriptors, protocol toggles).
    Reload,
    Quit(Sender<()>),
}

/// Starts the manager thread. Send `Msg::Rescan` on hotplug.
pub fn start(ctx: Arc<Ctx>) -> Sender<Msg> {
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(Msg::Rescan);
    std::thread::Builder::new().name("devices".into()).spawn(move || manager(ctx, rx)).unwrap();
    tx
}

struct Running {
    tx: Sender<Cmd>,
    done: Receiver<()>,
    /// identity of the physical attachment (path of the write collection + index)
    ident: String,
}

fn manager(ctx: Arc<Ctx>, rx: Receiver<Msg>) {
    let mut api = match { #[allow(deprecated)] HidApi::new_without_enumerate() } {
        Ok(a) => a,
        Err(_) => return,
    };
    let mut running: HashMap<String, Running> = HashMap::new();
    // A controller's XInput slot can come up a moment after its HID device:
    // one more look after every hotplug.
    let mut look: Option<Instant> = None;
    loop {
        let msg = match look.map(|t| t.saturating_duration_since(Instant::now())) {
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => return,
            },
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(m) => m,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    look = None;
                    let known = |s: &u32| running.get(&format!("XINPUT:{s}")).is_some_and(|r| r.done.try_recv() == Err(mpsc::TryRecvError::Empty));
                    if crate::drv_pad::xinput_slots().iter().all(known) {
                        continue;
                    }
                    Msg::Rescan
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            },
        };
        match msg {
            Msg::Quit(ack) => {
                for (_, r) in running.drain() {
                    let _ = r.tx.send(Cmd::Stop);
                    let _ = r.done.recv_timeout(Duration::from_millis(1500));
                }
                let _ = ack.send(());
                return;
            }
            Msg::Reload => {
                stop_all(&ctx, &mut running);
                rescan(&ctx, &mut api, &mut running);
            }
            Msg::Rescan => {
                // hotplug events come in bursts; let Windows finish
                std::thread::sleep(Duration::from_millis(300));
                let mut reload = false;
                while let Ok(m) = rx.try_recv() {
                    match m {
                        Msg::Quit(ack) => {
                            for (_, r) in running.drain() {
                                let _ = r.tx.send(Cmd::Stop);
                                let _ = r.done.recv_timeout(Duration::from_millis(1500));
                            }
                            let _ = ack.send(());
                            return;
                        }
                        Msg::Reload => reload = true,
                        Msg::Rescan => {}
                    }
                }
                if reload {
                    stop_all(&ctx, &mut running);
                }
                rescan(&ctx, &mut api, &mut running);
                look = Some(Instant::now() + Duration::from_secs(2));
            }
        }
    }
}

/// Stops every device thread, so the next rescan starts them afresh.
fn stop_all(ctx: &Arc<Ctx>, running: &mut HashMap<String, Running>) {
    for (k, r) in running.drain() {
        let _ = r.tx.send(Cmd::Stop);
        let _ = r.done.recv_timeout(Duration::from_millis(1500));
        ctx.reg.remove(&k);
    }
}

fn rescan(ctx: &Arc<Ctx>, api: &mut HidApi, running: &mut HashMap<String, Running>) {
    // drop threads whose device went away
    running.retain(|k, r| {
        let alive = r.done.try_recv() == Err(mpsc::TryRecvError::Empty);
        if !alive {
            ctx.reg.remove(k);
        }
        alive
    });
    let (hidpp_on, via_on) = ctx.cfg.lock().map(|c| (c.app.hidpp, c.app.via)).unwrap_or((true, true));
    let devs = hid::enumerate(api);
    let mut seen: Vec<String> = Vec::new();
    let mut plain = Vec::new();
    let paused = ctx.reg.paused.lock().unwrap().clone();
    for d in &devs {
        // a maker's firmware updater has the device; its thread stops below
        if paused.contains(&d.vid) {
            continue;
        }
        let mut handled = false;
        if d.vid == 0x046D && (d.has_page(0xFF00) || d.has_page(0xFF43)) {
            handled = true;
            if hidpp_on {
                for (key, idx, wpid) in logitech_slots(api, d) {
                    seen.push(key.clone());
                    let ident = format!("{:?}/{idx}", d.ifaces[0].path);
                    if running.get(&key).is_some_and(|r| r.ident == ident) {
                        continue;
                    }
                    if let Some(r) = running.remove(&key) {
                        let _ = r.tx.send(Cmd::Stop);
                    }
                    if let Some(r) = spawn_hidpp(ctx, api, d, key.clone(), idx, wpid, ident) {
                        running.insert(key, r);
                    }
                }
            }
        }
        if d.has_usage(crate::via::VIA_PAGE, crate::via::VIA_USAGE) {
            handled = true;
            // a Keychron Link while its own keyboard is on the cable: the cable has it
            let cabled = crate::drv_via::is_keychron_link(d.vid, d.pid)
                && keychron_link_paired(api, d).is_some_and(|(v, p)| devs.iter().any(|o| o.vid == v && o.pid == p && o.has_usage(crate::via::VIA_PAGE, crate::via::VIA_USAGE)));
            if via_on && !cabled {
                let key = format!("{:04X}:{:04X}", d.vid, d.pid);
                seen.push(key.clone());
                let ident = format!("{:?}", d.find(crate::via::VIA_PAGE, crate::via::VIA_USAGE).unwrap().path);
                if !running.get(&key).is_some_and(|r| r.ident == ident) {
                    if let Some(r) = running.remove(&key) {
                        let _ = r.tx.send(Cmd::Stop);
                    }
                    if let Some(r) = spawn_via(ctx, api, d, key.clone(), ident) {
                        running.insert(key, r);
                    }
                }
            }
        }
        // Sony controllers: their gamepad collection
        if d.vid == crate::drv_pad::SONY && (d.has_usage(1, 5) || d.has_usage(1, 4)) {
            if let Some((model, name)) = crate::drv_pad::sony_model(d.pid) {
                handled = true;
                let key = d.key();
                seen.push(key.clone());
                let path = d.find(1, 5).or_else(|| d.find(1, 4)).unwrap().path.clone();
                let ident = format!("{path:?}");
                if !running.get(&key).is_some_and(|r| r.ident == ident) {
                    if let Some(r) = running.remove(&key) {
                        let _ = r.tx.send(Cmd::Stop);
                    }
                    if let Some(r) = spawn_sony(ctx, api, d, &path, model, name, key.clone(), ident) {
                        running.insert(key, r);
                    }
                }
            }
        }
        // Xbox controllers on Bluetooth also show as HID; XInput has them
        if d.vid == crate::drv_pad::MICROSOFT && (d.has_usage(1, 5) || d.has_usage(1, 4)) {
            handled = true;
        }
        if !handled {
            if let Some(p) = plain_device(d) {
                plain.push(p);
            }
        }
    }
    // XInput controllers (Xbox and compatibles), by player slot
    for slot in crate::drv_pad::xinput_slots() {
        let key = format!("XINPUT:{slot}");
        seen.push(key.clone());
        if !running.contains_key(&key) {
            if let Some(r) = spawn_xinput(ctx, slot, key.clone()) {
                running.insert(key, r);
            }
        }
    }
    let gone: Vec<String> = running.keys().filter(|k| !seen.contains(k)).cloned().collect();
    for k in gone {
        if let Some(r) = running.remove(&k) {
            let _ = r.tx.send(Cmd::Stop);
        }
        ctx.reg.remove(&k);
    }
    plain.sort_by(|a, b| a.name.cmp(&b.name));
    plain.dedup_by(|a, b| a.vid == b.vid && a.pid == b.pid);
    *ctx.reg.plain.lock().unwrap() = plain;
    ctx.reg.put_txs(running);
}

impl Registry {
    fn put_txs(&self, running: &HashMap<String, Running>) {
        let mut t = self.txs.lock().unwrap();
        t.clear();
        for (k, r) in running {
            t.insert(k.clone(), r.tx.clone());
        }
        drop(t);
        (self.notify)();
    }
}

fn plain_device(d: &PhysDev) -> Option<Plain> {
    if d.product.is_empty() || d.manufacturer == "Microsoft" && d.product.contains("VHF") {
        return None;
    }
    let what = if d.has_usage(1, 2) {
        "Mouse"
    } else if d.has_usage(1, 6) {
        "Keyboard"
    } else if d.has_usage(1, 5) || d.has_usage(1, 4) {
        "Game controller"
    } else if d.has_page(0x0B) {
        "Headset"
    } else if d.has_page(0x59) {
        "Lighting"
    } else {
        return None;
    };
    Some(Plain { name: d.product.clone(), vid: d.vid, pid: d.pid, what: what.into(), release: d.release })
}

/// HID++ endpoints on a Logitech device: (key, device index, wireless pid).
fn logitech_slots(api: &HidApi, d: &PhysDev) -> Vec<(String, u8, u16)> {
    let is_receiver = d.has_usage(0xFF00, 1) && d.has_usage(0xFF00, 2) && !d.has_page(0xFF43) && d.product.to_lowercase().contains("receiver");
    if !is_receiver {
        return vec![(format!("{:04X}:{:04X}", d.vid, d.pid), 0xFF, d.pid)];
    }
    // Ask the receiver which slots are paired (HID++ 1.0 register 0xB5).
    let mut out = Vec::new();
    let short = d.find(0xFF00, 1).unwrap();
    let reads: Vec<_> = d.ifaces.iter().filter(|i| i.usage_page == 0xFF00).map(|i| i.path.clone()).collect();
    if let Some(l) = Link::open(api, &short.path, &reads, None) {
        for slot in 1..=6u8 {
            let q = [0x10u8, 0xFF, 0x83, 0xB5, 0x20 + slot - 1, 0, 0];
            if !l.write(&q) {
                break;
            }
            let r = l.wait(Duration::from_millis(300), |r| r.len() > 6 && r[1] == 0xFF && (r[2] == 0x83 || r[2] == 0x8F) && r[3] == 0xB5);
            match r {
                Some(r) if r[2] == 0x83 && r.len() >= 9 => {
                    let wpid = u16::from_be_bytes([r[7], r[8]]);
                    out.push((format!("{:04X}:{wpid:04X}", d.vid), slot, wpid));
                }
                _ => {}
            }
        }
    }
    out
}

/// The keyboard a Keychron Link is paired with (VID, PID), as it answers
/// itself (0xB2, read only).
fn keychron_link_paired(api: &HidApi, d: &PhysDev) -> Option<(u16, u16)> {
    let i = d.find(crate::via::VIA_PAGE, crate::via::VIA_USAGE)?;
    let l = Link::open(api, &i.path, &[i.path.clone()], None)?;
    crate::via::Via::guest(l).receiver_paired().map(|(_, v, p)| (v, p))
}

fn hidpp_link(api: &HidApi, d: &PhysDev, waker: Waker) -> Option<Link> {
    let (w, reads) = crate::probe::hidpp_paths(d)?;
    Link::open(api, &w, &reads, Some(waker)).map(|l| l.recording(&format!("{:04X}-{:04X} {}", d.vid, d.pid, d.product)))
}

fn spawn_hidpp(ctx: &Arc<Ctx>, api: &HidApi, d: &PhysDev, key: String, idx: u8, wpid: u16, ident: String) -> Option<Running> {
    let (tx, rx) = mpsc::channel();
    let t2 = tx.clone();
    let link = hidpp_link(api, d, Arc::new(move || {
        let _ = t2.send(Cmd::Input);
    }))?;
    let (done_tx, done) = mpsc::channel();
    let desc = descriptor::find(d.vid, wpid).or_else(|| descriptor::find(d.vid, d.pid));
    let conn = if idx == 0xFF { if d.pid & 0xFF00 == 0x0A00 { "Wireless" } else { "USB" } } else { "Lightspeed" };
    let receiver = if idx == 0xFF { String::new() } else { d.product.clone() };
    let ctx = ctx.clone();
    let (vid, pid) = (d.vid, wpid);
    std::thread::Builder::new()
        .name(format!("hidpp-{key}"))
        .spawn(move || {
            crate::drv_hidpp::run(link, idx, key, vid, pid, conn.into(), receiver, desc, rx, ctx);
            let _ = done_tx.send(());
        })
        .ok()?;
    Some(Running { tx, done, ident })
}

#[allow(clippy::too_many_arguments)]
fn spawn_sony(ctx: &Arc<Ctx>, api: &HidApi, d: &PhysDev, path: &std::ffi::CString, model: crate::drv_pad::Sony, name: &'static str, key: String, ident: String) -> Option<Running> {
    let dev = api.open_path(path).ok()?;
    // Bluetooth HID devices carry the HID service UUID in their path
    let bt = path.to_string_lossy().to_lowercase().contains("00001124-0000-1000-8000-00805f9b34fb");
    let (tx, rx) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    let ctx = ctx.clone();
    let (vid, pid) = (d.vid, d.pid);
    std::thread::Builder::new()
        .name(format!("pad-{key}"))
        .spawn(move || {
            crate::drv_pad::run_sony(dev, bt, model, name, key, vid, pid, rx, ctx);
            let _ = done_tx.send(());
        })
        .ok()?;
    Some(Running { tx, done, ident })
}

fn spawn_xinput(ctx: &Arc<Ctx>, slot: u32, key: String) -> Option<Running> {
    let (tx, rx) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name(format!("xinput-{slot}"))
        .spawn(move || {
            crate::drv_pad::run_xinput(slot, key, rx, ctx);
            let _ = done_tx.send(());
        })
        .ok()?;
    Some(Running { tx, done, ident: format!("xinput/{slot}") })
}

fn spawn_via(ctx: &Arc<Ctx>, api: &HidApi, d: &PhysDev, key: String, ident: String) -> Option<Running> {
    let (tx, rx) = mpsc::channel();
    let i = d.find(crate::via::VIA_PAGE, crate::via::VIA_USAGE)?;
    let link = Link::open(api, &i.path, &[i.path.clone()], None)?.recording(&format!("{:04X}-{:04X} {}", d.vid, d.pid, d.product));
    let (done_tx, done) = mpsc::channel();
    let desc = descriptor::find(d.vid, d.pid);
    let ctx = ctx.clone();
    let (vid, pid, product) = (d.vid, d.pid, d.product.clone());
    std::thread::Builder::new()
        .name(format!("via-{key}"))
        .spawn(move || {
            crate::drv_via::run(link, key, vid, pid, product, desc, rx, ctx);
            let _ = done_tx.send(());
        })
        .ok()?;
    Some(Running { tx, done, ident })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_texts() {
        assert_eq!(duration_text(0), "Never");
        assert_eq!(duration_text(30), "30 s");
        assert_eq!(duration_text(300), "5 min");
        assert_eq!(duration_text(90), "1 min 30 s");
        assert_eq!(duration_text(3600), "1 h");
        assert_eq!(duration_text(5400), "1 h 30 min");
    }

    #[test]
    fn timer_options_hold_the_current_value() {
        let t = Timer::new("off", "", "", 45, &[0, 60, 30]);
        assert_eq!(t.options(), vec![30, 45, 60, 0]);
        let t = Timer::new("off", "", "", 60, &[60, 300]);
        assert_eq!(t.options(), vec![60, 300]);
    }
}
