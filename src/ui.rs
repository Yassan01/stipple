//! The window and everything behind it. Pages are rebuilt from device
//! snapshots and the config whenever something changes; callbacks become
//! device commands and config edits. The window is dropped entirely while
//! Stipple sits in the tray, so a closed window costs no memory.

use crate::config::{Config, Value};
use crate::devices::{self, Cmd, Ctx, DevState, Msg, Registry};
use crate::audio::{self, Flow};
use crate::{drv_hidpp, keycodes, tray, updates, winsys};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

slint::include_modules!();

// ---------- constants ----------

const ACCENTS: [(&str, u32, u32); 5] = [("mono", 0, 0), ("blue", 0x7AA2FF, 0x2F5BD3), ("green", 0x5BD08F, 0x17824A), ("amber", 0xF2B347, 0x9A6200), ("violet", 0xB19CFF, 0x5B3FD0)];
const THEMES: [(&str, &str); 3] = [("dark", "Dark"), ("light", "Light"), ("system", "System")];
const DOTS: [(&str, &str, f32); 3] = [("faint", "Faint", 0.13), ("visible", "Visible", 0.24), ("off", "Off", 0.0)];
const LOGI_COLORS: [u32; 10] = [0xFFFFFF, 0xFF3B30, 0xFF9500, 0xFFCC00, 0x34C759, 0x00C7BE, 0x0A84FF, 0x5E5CE6, 0xBF5AF2, 0xFF2D55];
/// What the lighting summary calls each of them
const LOGI_COLOR_NAMES: [&str; 10] = ["white", "red", "orange", "yellow", "green", "teal", "blue", "indigo", "purple", "pink"];
/// (hue, saturation) on QMK's 0–255 scale
const KB_COLORS: [(u8, u8); 9] = [(0, 0), (0, 255), (21, 255), (43, 255), (85, 255), (128, 255), (170, 255), (191, 255), (234, 255)];
const EQ_PRESETS: [(&str, [i8; 10]); 4] = [
    ("Flat", [0; 10]),
    ("Bass", [6, 5, 4, 2, 0, 0, 0, 0, 0, 0]),
    ("Voice", [-4, -3, -1, 0, 2, 3, 3, 2, 0, -2]),
    ("Bright", [0, 0, 0, 0, 0, 1, 2, 3, 4, 4]),
];
/// QMK SOCD types offered for WASD
const SOCD: [(u8, &str); 4] = [(0, "Off"), (3, "Last input"), (1, "Deeper press"), (6, "Neutral")];
/// Windows shell processes that shouldn't flip profiles back and forth
const SHELL: [&str; 6] = ["explorer.exe", "searchhost.exe", "shellexperiencehost.exe", "startmenuexperiencehost.exe", "lockapp.exe", "stipple.exe"];
const PAGES: [&str; 4] = ["other", "profiles", "windows", "settings"];

// ---------- colors ----------

fn rgb(v: u32) -> Color {
    Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn rgba(v: u32, a: u8) -> Color {
    Color::from_argb_u8(a, (v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::from_argb_u8(l(a.alpha(), b.alpha()), l(a.red(), b.red()), l(a.green(), b.green()), l(a.blue(), b.blue()))
}

fn hsv(h: f32, s: f32, v: f32) -> Color {
    let c = v * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let f = |u: f32| ((u + m) * 255.0).round() as u8;
    Color::from_rgb_u8(f(r), f(g), f(b))
}

fn qmk_color(h: u8, s: u8) -> Color {
    hsv(h as f32 * 360.0 / 255.0, s as f32 / 255.0, 1.0)
}

#[derive(Clone, Copy)]
struct Pal {
    light: bool,
    bg: Color,
    surface: Color,
    surface2: Color,
    line: Color,
    line2: Color,
    text: Color,
    text2: Color,
    muted: Color,
    key: Color,
    popup: Color,
    warn: Color,
    accent: Color,
    accent_fg: Color,
}

fn palette(light: bool, accent: &str) -> Pal {
    let mut p = if light {
        Pal {
            light,
            bg: rgb(0xF5F5F2),
            surface: rgba(0, 0x0A),
            surface2: rgba(0, 0x12),
            line: rgba(0, 0x14),
            line2: rgba(0, 0x2A),
            text: rgb(0x121211),
            text2: rgb(0x45453F),
            muted: rgb(0x696964),
            key: rgb(0xFFFFFF),
            popup: rgb(0xFFFFFF),
            warn: rgb(0x9A6200),
            accent: rgb(0x121211),
            accent_fg: rgb(0xF5F5F2),
        }
    } else {
        Pal {
            light,
            bg: rgb(0x0B0B0A),
            surface: rgba(0xFFFFFF, 0x09),
            surface2: rgba(0xFFFFFF, 0x12),
            line: rgba(0xFFFFFF, 0x13),
            line2: rgba(0xFFFFFF, 0x29),
            text: rgb(0xEDEDEA),
            text2: rgb(0xB5B5B0),
            muted: rgb(0x83837E),
            key: rgb(0x161615),
            popup: rgb(0x171716),
            warn: rgb(0xE5A73B),
            accent: rgb(0xEDEDEA),
            accent_fg: rgb(0x0B0B0A),
        }
    };
    if let Some(a) = ACCENTS.iter().find(|a| a.0 == accent && a.1 != 0) {
        p.accent = rgb(if light { a.2 } else { a.1 });
        p.accent_fg = if light { rgb(0xFFFFFF) } else { rgb(0x0B0B0A) };
    }
    p
}

// ---------- page description (plain Rust, turned into Slint data) ----------

#[derive(Clone, Default)]
struct Row {
    id: String,
    kind: i32,
    label: String,
    sub: String,
    on: bool,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    unit: String,
    decimals: i32,
    opts: Vec<String>,
    sel: i32,
    mono: bool,
    primary: bool,
    text: String,
    colors: Vec<Color>,
    enabled: bool,
}

impl Row {
    fn new(id: &str, kind: i32, label: &str, sub: &str) -> Row {
        Row { id: id.into(), kind, label: label.into(), sub: sub.into(), sel: -1, enabled: true, ..Default::default() }
    }
    fn toggle(id: &str, label: &str, sub: &str, on: bool) -> Row {
        Row { on, ..Row::new(id, 0, label, sub) }
    }
    #[allow(clippy::too_many_arguments)]
    fn range(id: &str, label: &str, sub: &str, value: f32, min: f32, max: f32, step: f32, decimals: i32, unit: &str) -> Row {
        Row { value, min, max, step, decimals, unit: unit.into(), ..Row::new(id, 1, label, sub) }
    }
    fn seg(id: &str, label: &str, sub: &str, opts: Vec<String>, sel: i32) -> Row {
        Row { opts, sel, ..Row::new(id, 2, label, sub) }
    }
    fn button(id: &str, label: &str, sub: &str, text: &str, primary: bool) -> Row {
        Row { text: text.into(), primary, ..Row::new(id, 3, label, sub) }
    }
    fn text(label: &str, sub: &str, text: &str) -> Row {
        Row { text: text.into(), ..Row::new("", 4, label, sub) }
    }
    fn swatches(id: &str, label: &str, sub: &str, colors: Vec<Color>, sel: i32) -> Row {
        Row { colors, sel, ..Row::new(id, 5, label, sub) }
    }
    fn select(id: &str, label: &str, sub: &str, opts: Vec<String>, sel: i32) -> Row {
        Row { opts, sel, ..Row::new(id, 7, label, sub) }
    }
    fn field(id: &str, label: &str, sub: &str, text: &str, placeholder: &str) -> Row {
        Row { text: text.into(), unit: placeholder.into(), ..Row::new(id, 8, label, sub) }
    }
    fn note(label: &str, sub: &str) -> Row {
        Row::new("", 9, label, sub)
    }
    fn mono(mut self) -> Row {
        self.mono = true;
        self
    }
    fn enabled(mut self, on: bool) -> Row {
        self.enabled = on;
        self
    }
}

/// What an update check found, one line each, for the notification.
fn update_lines(f: &updates::Found) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(a) = &f.app {
        lines.push(format!("Stipple {}", a.version));
    }
    for (d, name, _) in &f.drivers {
        lines.push(format!("{name} driver v{}", d.version));
    }
    for x in f.firmware.iter().filter(|x| x.newer) {
        lines.push(format!("{} firmware {}", x.name, x.fw.version));
    }
    lines
}

/// Puts the versions the devices report now into the firmware entries:
/// (anything changed, an entry became newer than the device).
fn live_versions(f: &mut updates::Found, devs: &[DevState]) -> (bool, bool) {
    let (mut changed, mut newly) = (false, false);
    for x in f.firmware.iter_mut() {
        let Some(d) = devs.iter().find(|d| !d.firmware.is_empty() && format!("{:04X}:{:04X}", d.vid, d.pid) == x.dev) else { continue };
        if d.firmware == x.cur {
            continue;
        }
        let was = x.newer;
        x.cur = d.firmware.clone();
        x.newer = !x.fw.version.is_empty() && updates::newer(&x.fw.version, &x.cur);
        changed = true;
        newly |= x.newer && !was;
    }
    (changed, newly)
}

/// The firmware row for one device's catalog entry (index `i` in
/// `Found::firmware`); `who` names the device where the page doesn't.
fn fw_row(i: usize, x: &updates::FwFound, job: Option<&(String, String)>, who: Option<&str>) -> Row {
    use updates::Method;
    let f = &x.fw;
    let id = format!("upd.fw.{i}");
    // "K10 HE firmware …" in lists, "Firmware …" on the device's own page
    let title = |rest: String| match who {
        Some(w) => format!("{w} firmware{rest}"),
        None => format!("Firmware{rest}"),
    };
    if let Some((_, status)) = job.filter(|j| j.0 == x.dev) {
        return Row::button(&id, &title(" update".into()), status, "Updating…", false).enabled(false);
    }
    let how = match f.method() {
        Method::Tool => format!("Stipple downloads the updater, checks that it's the one signed by {}, and starts it.", f.signer.trim()),
        Method::Web => "It runs in the maker's updater page, in Chrome or Edge.".to_string(),
        Method::App if f.notes.trim().is_empty() => "The maker ships it only inside its own app.".to_string(),
        Method::App => String::new(),
        Method::Page => String::new(),
    };
    let known = !f.version.is_empty() && !x.cur.is_empty();
    let (label, lead) = if x.newer {
        (title(format!(" {} is out", f.version)), format!("Installed: {}.", x.cur))
    } else if known {
        (title(" is up to date".into()), format!("{} is the latest.", f.version))
    } else {
        (title(" updates".into()), String::new())
    };
    let button = match f.method() {
        Method::Tool if x.newer => "Update",
        Method::Tool => "Run updater",
        Method::Web => "Open updater",
        Method::App | Method::Page => "Open page",
    };
    let sub: Vec<&str> = [lead.as_str(), f.notes.trim(), how.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
    Row::button(&id, &label, &sub.join(" "), button, x.newer)
}

#[derive(Default)]
struct Hero {
    label: String,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    log: bool,
    decimals: i32,
    unit: String,
    note: String,
    interactive: bool,
    dots: i32,
    marks: Vec<f32>,
    scale: Vec<String>,
    modes: Vec<String>,
    mode: i32,
    /// draw the slider in the warning color (muted)
    warn: bool,
}

struct Head {
    name: String,
    meta: Vec<String>,
    bat: i32,
    charging: bool,
    status: String,
}

struct EqP {
    bands: Vec<EqBand>,
    max: f32,
    curve: String,
    fill: String,
    preset: i32,
    note: String,
}

struct KbP {
    w: f32,
    h: f32,
    legend: bool,
    note: String,
    keys: Vec<KeyData>,
}

struct KmP {
    layers: Vec<String>,
    layer: i32,
    from: String,
    to: String,
    groups: Vec<String>,
    group: i32,
    items: Vec<String>,
    item: i32,
}

#[derive(Default)]
struct Page {
    crumb: (String, String),
    head: Option<Head>,
    tabs: Vec<String>,
    tab: i32,
    title: Option<(String, String, Vec<String>)>,
    hero: Option<Hero>,
    stages: Vec<String>,
    stage: i32,
    stage_note: String,
    stage_editable: bool,
    dots: Vec<LightDot>,
    eq: Option<EqP>,
    kb: Option<KbP>,
    km: Option<KmP>,
    profiles: Vec<ProfileData>,
    sections: Vec<(String, Vec<Row>)>,
}

// ---------- UI state ----------

#[derive(Default, Clone)]
struct KbUi {
    layer: Option<u8>,
    sel: Vec<usize>,
    per_key: bool,
    group: usize,
    km_key: Option<usize>,
}

#[derive(Default)]
struct UiState {
    /// "" = first device, a device key, or one of PAGES
    view: String,
    tabs: HashMap<String, usize>,
    kb: HashMap<String, KbUi>,
    /// the lighting zone each device's Lighting tab edits: 0 all, n zone n
    light_zone: HashMap<String, usize>,
    editing: i32,
    edit_name: String,
    edit_apps: String,
    toast: String,
    found: Option<updates::Found>,
    update_status: String,
    checking: bool,
    notified: String,
    /// a maker's firmware updater being fetched or run: (device VID:PID, status)
    fw_job: Option<(String, String)>,
    /// the device (key) whose Update button was clicked once and now asks to confirm
    dfu_confirm: Option<String>,
    ghub: bool,
    ghub_dismissed: bool,
    ghub_import: String,
    /// the device report: being written, and what came of the last one
    reporting: bool,
    report: String,
    /// a device arrived during an update check: check again afterwards
    recheck: bool,
    warned: HashSet<String>,
    manual_profile: String,
    auto: bool,
    last_fg: String,
    balloon_view: Option<String>,
    pending: Vec<(String, String, Value)>,
}

#[derive(Default)]
struct Lists {
    s: RefCell<HashMap<String, (Vec<SharedString>, ModelRc<SharedString>)>>,
    f: RefCell<HashMap<String, (Vec<f32>, ModelRc<f32>)>>,
    c: RefCell<HashMap<String, (Vec<Color>, ModelRc<Color>)>>,
}

/// A model per slot that is only replaced when its contents change, so Slint
/// doesn't rebuild repeated elements on every refresh.
fn cached<T: Clone + PartialEq + 'static>(map: &RefCell<HashMap<String, (Vec<T>, ModelRc<T>)>>, key: &str, v: Vec<T>) -> ModelRc<T> {
    let mut m = map.borrow_mut();
    if let Some((old, rc)) = m.get(key) {
        if *old == v {
            return rc.clone();
        }
    }
    let rc = ModelRc::new(VecModel::from(v.clone()));
    m.insert(key.to_string(), (v, rc.clone()));
    rc
}

/// Update a persistent model in place.
fn sync<T: Clone + PartialEq + 'static>(m: &VecModel<T>, v: Vec<T>) {
    if m.row_count() != v.len() {
        m.set_vec(v);
        return;
    }
    for (i, x) in v.into_iter().enumerate() {
        if m.row_data(i).as_ref() != Some(&x) {
            m.set_row_data(i, x);
        }
    }
}

#[derive(Default)]
struct Models {
    devices: Rc<VecModel<NavDev>>,
    meta: Rc<VecModel<SharedString>>,
    tabs: Rc<VecModel<SharedString>>,
    actions: Rc<VecModel<SharedString>>,
    stages: Rc<VecModel<SharedString>>,
    dots: Rc<VecModel<LightDot>>,
    keys: Rc<VecModel<KeyData>>,
    profiles: Rc<VecModel<ProfileData>>,
    sections: Rc<VecModel<SectionData>>,
    rows: RefCell<Vec<Rc<VecModel<RowData>>>>,
    bands: Rc<VecModel<EqBand>>,
}

struct App {
    cfg: Arc<Mutex<Config>>,
    reg: Arc<Registry>,
    mgr: Sender<Msg>,
    ui: RefCell<Option<MainWindow>>,
    st: RefCell<UiState>,
    m: Models,
    lists: Lists,
    save_timer: Timer,
    toast_timer: Timer,
    send_timer: Timer,
    slow_timer: Timer,
    /// re-reads Windows volume once a second while a sound page is open
    audio_timer: Timer,
    /// keeps the key test reading while its page is on screen
    test_timer: Timer,
    test_page: RefCell<Option<String>>,
    /// Windows sound endpoints by (device, direction), resolved on first use
    audio: RefCell<HashMap<(String, Flow), audio::Endpoint>>,
    /// what the open sound page shows: (volume, muted)
    audio_seen: Cell<Option<(f32, bool)>>,
    audio_page: Cell<Option<Flow>>,
    /// Logitech package check per device and firmware (reads files, so once)
    dfu_checked: RefCell<HashMap<String, Rc<crate::dfu::Plan>>>,
    /// writes a Logitech firmware package to a device; Stipple must not end before it
    dfu_thread: RefCell<Option<std::thread::JoinHandle<()>>>,
    /// a Logitech firmware package is downloading
    dfu_fetching: Cell<bool>,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

fn with_app(f: impl FnOnce(&Rc<App>)) {
    let a = APP.with(|a| a.borrow().clone());
    if let Some(a) = a {
        f(&a);
    }
}

static PENDING: AtomicBool = AtomicBool::new(false);

/// Called from device threads; coalesces into one refresh on the UI thread.
fn request_refresh() {
    if !PENDING.swap(true, Ordering::AcqRel) {
        let _ = slint::invoke_from_event_loop(|| {
            PENDING.store(false, Ordering::Release);
            with_app(|a| a.refresh());
        });
    }
}

macro_rules! put {
    ($ui:expr, $get:ident, $set:ident, $v:expr) => {{
        let v = $v;
        if $ui.$get() != v {
            $ui.$set(v);
        }
    }};
}

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

fn strs<S: AsRef<str>>(v: &[S]) -> Vec<String> {
    v.iter().map(|s| s.as_ref().to_string()).collect()
}

fn fmt_num(v: f32) -> String {
    if v >= 10000.0 && v % 1000.0 == 0.0 {
        format!("{}k", v / 1000.0)
    } else {
        format!("{}", v.round() as i64)
    }
}

fn ago(secs: u64) -> String {
    let d = winsys::now_secs().saturating_sub(secs);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86399 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86400),
    }
}

/// "red" for a color from the palette, else "#RRGGBB".
fn color_name(c: [u8; 3]) -> String {
    let v = u32::from_be_bytes([0, c[0], c[1], c[2]]);
    LOGI_COLORS.iter().position(|&x| x == v).map(|i| LOGI_COLOR_NAMES[i].to_string()).unwrap_or_else(|| format!("#{}", hex(c)))
}

fn hex(c: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

fn groups() -> &'static Vec<(&'static str, Vec<(u16, String)>)> {
    static G: OnceLock<Vec<(&'static str, Vec<(u16, String)>)>> = OnceLock::new();
    G.get_or_init(keycodes::groups)
}

fn mode_of(it: impl Iterator<Item = u8>) -> Option<u8> {
    let mut n = [0u32; 256];
    for x in it {
        n[x as usize] += 1;
    }
    let (i, c) = n.iter().enumerate().max_by_key(|(_, c)| **c)?;
    (*c > 0).then_some(i as u8)
}

fn eq_paths(g: &[i8], max: f32) -> (String, String) {
    if g.is_empty() {
        return (String::new(), String::new());
    }
    let n = g.len();
    let mut p: Vec<(f32, f32)> = vec![(0.0, 100.0 - g[0] as f32 * 70.0 / max)];
    p.extend(g.iter().enumerate().map(|(i, &v)| ((i as f32 + 0.5) / n as f32 * 1000.0, 100.0 - v as f32 * 70.0 / max)));
    p.push((1000.0, 100.0 - g[n - 1] as f32 * 70.0 / max));
    let mut d = format!("M {:.1} {:.1}", p[0].0, p[0].1);
    for i in 0..p.len() - 1 {
        let p0 = p[i.saturating_sub(1)];
        let (p1, p2) = (p[i], p[i + 1]);
        let p3 = p[(i + 2).min(p.len() - 1)];
        let c1 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
        let c2 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
        d += &format!(" C {:.1} {:.1} {:.1} {:.1} {:.1} {:.1}", c1.0, c1.1, c2.0, c2.1, p2.0, p2.1);
    }
    let fill = format!("{d} L 1000 100 L 0 100 Z");
    (d, fill)
}

fn freq_label(f: u16) -> String {
    if f >= 1000 {
        let k = f as f32 / 1000.0;
        if k.fract() == 0.0 {
            format!("{}k", k as u32)
        } else {
            format!("{k:.1}k")
        }
    } else {
        f.to_string()
    }
}

fn tabs_for(d: &DevState) -> Vec<&'static str> {
    let mut t = Vec::new();
    if let Some(m) = &d.mouse {
        t.push("Sensitivity");
        if !m.buttons.is_empty() {
            t.push("Buttons");
        }
    }
    if d.headset.is_some() {
        // volume and mic level come from Windows, so every headset has both
        t.push("Sound");
        t.push("Microphone");
        if d.headset.as_ref().is_some_and(|h| !h.keys.is_empty()) {
            t.push("Buttons");
        }
    }
    if let Some(k) = &d.keyboard {
        if k.analog.is_some() {
            t.push("Actuation");
            t.push("Key test");
        }
        if !k.layout.is_empty() && !k.keymap.is_empty() {
            t.push("Keymap");
        }
        if k.rgb.is_some() {
            t.push("Lighting");
        }
    }
    if d.pad.is_some() {
        t.push("Test");
    }
    if d.light.is_some() {
        t.push("Lighting");
    }
    t.push("Device");
    t
}

/// The value a device currently runs with, for seeding the Default profile.
fn dev_value(d: &DevState, k: &str) -> Option<Value> {
    if let Some(m) = &d.mouse {
        match k {
            "dpi.stages" => return Some(Value::List(m.stages.iter().map(|&x| x as i64).collect())),
            "dpi.stage" => return Some(Value::Int(m.stage as i64)),
            "rate" if m.rate > 0 => return Some(Value::Int(m.rate as i64)),
            "software" => return Some(Value::Bool(m.software)),
            _ => {}
        }
        if let Some(n) = k.strip_prefix("button.").and_then(|n| n.parse::<usize>().ok()) {
            return m.buttons.get(n.wrapping_sub(1)).map(|b| Value::Str(b.1.clone()));
        }
    }
    if let (Some(l), Some(rest)) = (&d.light, k.strip_prefix("light.")) {
        // "light.2.color" is zone 2's; "light.color" is read from zone 1
        let (z, prop) = match rest.split_once('.') {
            Some((n, p)) => (n.parse::<usize>().ok().and_then(|n| n.checked_sub(1)), p),
            None => (Some(0), rest),
        };
        if let Some(x) = z.and_then(|z| l.per.get(z)) {
            match prop {
                "effect" if !x.effect.is_empty() => return Some(Value::Str(x.effect.clone())),
                "color" => return Some(Value::Str(hex(x.color))),
                "bright" => return Some(Value::Int(x.bright as i64)),
                _ => {}
            }
        }
    }
    if let Some(h) = &d.headset {
        match k {
            "sidetone" => return h.sidetone.map(|s| Value::Int(s as i64)),
            "eq" => return h.eq.as_ref().map(|e| Value::List(e.gains.iter().map(|&g| g as i64).collect())),
            "eq.preset" => return h.eq.as_ref().map(|e| Value::Str(e.preset.clone())),
            "voice" => return h.voice.map(Value::Bool),
            _ => {}
        }
        if let Some(n) = k.strip_prefix("key.").and_then(|n| n.parse::<usize>().ok()) {
            return h.keys.get(n.wrapping_sub(1)).map(|b| Value::Str(b.1.clone()));
        }
    }
    if let Some(kb) = &d.keyboard {
        if k == "slot" {
            return Some(Value::Int(kb.slot as i64));
        }
    }
    if let Some(t) = k.strip_prefix("sleep.").and_then(|id| d.timers.iter().find(|t| t.id == id)) {
        return Some(Value::Int(t.secs as i64));
    }
    None
}

/// Keyboard settings live on the keyboard; only the analog slot is part of a
/// Stipple profile.
fn in_profile(d: &DevState, k: &str) -> bool {
    // one-off actions (rumble test, key test reset), never stored
    if k.starts_with("pad.") || k.starts_with("test.") {
        return false;
    }
    if d.protocol.starts_with("QMK") {
        k == "slot"
    } else {
        true
    }
}

fn dot_tile() -> Image {
    let n = 14u32;
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(n, n);
    let px = buf.make_mut_slice();
    for y in 0..n {
        for x in 0..n {
            let d = ((x as f32 + 0.5 - 7.0).powi(2) + (y as f32 + 0.5 - 7.0).powi(2)).sqrt();
            let a = (1.6 - d).clamp(0.0, 1.0);
            px[(y * n + x) as usize] = Rgba8Pixel { r: 255, g: 255, b: 255, a: (a * 255.0) as u8 };
        }
    }
    Image::from_rgba8(buf)
}

fn logo_image(c: Color) -> Image {
    let rgba = tray::logo_rgba(64, [c.red(), c.green(), c.blue()]);
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, 64, 64))
}

fn hwnd(ui: &MainWindow) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let h = ui.window().window_handle();
    match h.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
        _ => None,
    }
}

// ---------- startup ----------

pub fn run(hidden: bool, view: Option<String>) {
    // The UI backend must exist on this thread before device threads post to it.
    if slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select().is_err() {
        return;
    }
    let (mut cfg, unreadable) = Config::open(&crate::config::dir().join("config.toml"));
    cfg.app.autostart = winsys::autostart_get();
    // First start after G HUB: bring its settings over, once.
    let imported = if !cfg.app.ghub_imported && crate::ghub::available() {
        crate::ghub::import(&mut cfg).ok().inspect(|_| cfg.save())
    } else {
        None
    };
    let hidden = hidden || cfg.app.start_minimized;
    let manual = cfg.app.active_profile.clone();
    let (view, tab) = match view.as_deref().and_then(|v| v.split_once('#')) {
        Some((v, t)) => (v.to_string(), t.parse::<usize>().ok()),
        None => (view.unwrap_or_default(), None),
    };
    let cfg = Arc::new(Mutex::new(cfg));
    let reg = Registry::new(Box::new(request_refresh));
    let mgr = devices::start(Arc::new(Ctx { cfg: cfg.clone(), reg: reg.clone() }));
    let tray_mgr = Mutex::new(mgr.clone());
    tray::start(move |e| {
        if let tray::Event::DevicesChanged = e {
            let _ = tray_mgr.lock().unwrap().send(Msg::Rescan);
            return;
        }
        let _ = slint::invoke_from_event_loop(move || with_app(|a| a.tray_event(e)));
    });
    let app = App::new(cfg, reg, mgr, UiState { editing: -1, manual_profile: manual, view: view.clone(), ..Default::default() });
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    if let Some(t) = tab {
        app.st.borrow_mut().tabs.insert(view, t);
    }
    app.apply_windows();
    if let Some(r) = imported {
        app.balloon("Settings imported from G HUB", &r.join(" · "), Some("settings"));
    }
    app.check_ghub();
    if app.st.borrow().ghub {
        tray::update(|s| s.balloon = Some(("G HUB is running".into(), "Quit G HUB so it doesn't fight Stipple over your devices.".into())));
    }
    if let Some(text) = unreadable {
        app.balloon("Your settings could not be read", &text, Some("settings"));
    }
    // once a minute: G HUB check, daily update check
    app.slow_timer.start(TimerMode::Repeated, Duration::from_secs(60), || {
        with_app(|a| {
            a.check_ghub();
            a.maybe_check_updates();
        })
    });
    Timer::single_shot(Duration::from_secs(15), || with_app(|a| a.maybe_check_updates()));
    if hidden {
        Timer::single_shot(Duration::from_secs(8), winsys::trim_memory);
    } else {
        app.show();
    }
    app.refresh();
    let _ = slint::run_event_loop_until_quit();
}

impl App {
    fn new(cfg: Arc<Mutex<Config>>, reg: Arc<Registry>, mgr: Sender<Msg>, st: UiState) -> Rc<App> {
        Rc::new(App {
            cfg,
            reg,
            mgr,
            ui: RefCell::new(None),
            st: RefCell::new(st),
            m: Models::default(),
            lists: Lists::default(),
            save_timer: Timer::default(),
            toast_timer: Timer::default(),
            send_timer: Timer::default(),
            slow_timer: Timer::default(),
            audio_timer: Timer::default(),
            test_timer: Timer::default(),
            test_page: RefCell::new(None),
            audio: RefCell::new(HashMap::new()),
            audio_seen: Cell::new(None),
            audio_page: Cell::new(None),
            dfu_checked: Default::default(),
            dfu_fetching: Cell::new(false),
            dfu_thread: Default::default(),
        })
    }

    // ---------- window lifetime ----------

    fn ui(&self) -> Option<MainWindow> {
        self.ui.borrow().as_ref().map(|u| u.clone_strong())
    }

    fn show(self: &Rc<Self>) {
        if let Some(ui) = self.ui() {
            let _ = ui.show();
            if let Some(h) = hwnd(&ui) {
                winsys::focus(h);
            }
            return;
        }
        let Ok(ui) = MainWindow::new() else { return };
        self.wire(&ui);
        ui.set_devices(ModelRc::from(self.m.devices.clone()));
        ui.set_dev_meta(ModelRc::from(self.m.meta.clone()));
        ui.set_tabs(ModelRc::from(self.m.tabs.clone()));
        ui.set_page_actions(ModelRc::from(self.m.actions.clone()));
        ui.set_stages(ModelRc::from(self.m.stages.clone()));
        ui.set_light_dots(ModelRc::from(self.m.dots.clone()));
        ui.set_keys(ModelRc::from(self.m.keys.clone()));
        ui.set_profiles(ModelRc::from(self.m.profiles.clone()));
        ui.set_sections(ModelRc::from(self.m.sections.clone()));
        ui.set_dot_tile(dot_tile());
        *self.ui.borrow_mut() = Some(ui.clone_strong());
        self.apply_theme();
        self.refresh();
        let _ = ui.show();
        self.apply_theme();
        if let Some(h) = hwnd(&ui) {
            winsys::focus(h);
        }
    }

    fn window_closed(&self) {
        let to_tray = self.cfg.lock().map(|c| c.app.close_to_tray).unwrap_or(true);
        if !to_tray {
            Timer::single_shot(Duration::ZERO, || with_app(|a| a.quit()));
            return;
        }
        // Drop the whole window (and its pixel buffers) once Slint is done with it.
        Timer::single_shot(Duration::from_millis(50), || {
            with_app(|a| {
                let ui = a.ui.borrow_mut().take();
                drop(ui);
                a.st.borrow_mut().editing = -1;
                a.st.borrow_mut().dfu_confirm = None;
                a.audio_timer.stop();
                a.test_timer.stop();
                a.audio.borrow_mut().clear();
            })
        });
        Timer::single_shot(Duration::from_millis(600), winsys::trim_memory);
    }

    fn quit(&self) {
        if self.dfu_thread.borrow().as_ref().is_some_and(|t| !t.is_finished()) {
            self.balloon("A firmware update is running", "Keep the cable plugged in. You can quit Stipple once the update is done.", None);
            return;
        }
        if let Ok(c) = self.cfg.lock() {
            c.save();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self.mgr.send(Msg::Quit(tx));
        let _ = rx.recv_timeout(Duration::from_secs(4));
        tray::stop();
        if let Some(ui) = self.ui.borrow_mut().take() {
            let _ = ui.hide();
        }
        let _ = slint::quit_event_loop();
    }

    fn pal(&self) -> Pal {
        let c = self.cfg.lock().unwrap();
        let light = match c.app.theme.as_str() {
            "light" => true,
            "system" => winsys::apps_light(),
            _ => false,
        };
        palette(light, &c.app.accent)
    }

    fn apply_theme(&self) {
        let Some(ui) = self.ui() else { return };
        let p = self.pal();
        let t = ui.global::<Theme>();
        t.set_bg(p.bg);
        t.set_surface(p.surface);
        t.set_surface2(p.surface2);
        t.set_line(p.line);
        t.set_line2(p.line2);
        t.set_text(p.text);
        t.set_text2(p.text2);
        t.set_muted(p.muted);
        t.set_key(p.key);
        t.set_popup(p.popup);
        t.set_warn(p.warn);
        t.set_accent(p.accent);
        t.set_accent_fg(p.accent_fg);
        let dots = self.cfg.lock().unwrap().app.dots.clone();
        let op = DOTS.iter().find(|d| d.0 == dots).map(|d| d.2).unwrap_or(0.075);
        ui.set_dot_opacity(if p.light { op * 1.3 } else { op });
        ui.set_win_icon(logo_image(p.text));
        if let Some(h) = hwnd(&ui) {
            winsys::dark_title(h, !p.light);
        }
    }

    fn wire(&self, ui: &MainWindow) {
        ui.window().on_close_requested(|| {
            with_app(|a| a.window_closed());
            slint::CloseRequestResponse::HideWindow
        });
        ui.on_nav(|id| with_app(|a| a.nav(&id)));
        ui.on_pick_tab(|i| with_app(|a| a.pick_tab(i)));
        ui.on_hero_set(|v| with_app(|a| a.hero_set(v)));
        ui.on_hero_mode(|i| with_app(|a| a.hero_mode(i)));
        ui.on_stage_pick(|i| with_app(|a| a.dev_set("dpi.stage", Value::Int(i as i64))));
        ui.on_stage_edit(|i, t| with_app(|a| a.stage_edit(i as usize, &t)));
        ui.on_key_pick(|i| with_app(|a| a.key_pick(i as usize)));
        ui.on_eq_set(|i, v| with_app(|a| a.eq_set(i as usize, v)));
        ui.on_eq_preset(|i| with_app(|a| a.eq_preset(i as usize)));
        ui.on_km_layer(|i| with_app(|a| a.km(|k| k.layer = Some(i as u8))));
        ui.on_km_group(|i| with_app(|a| a.km(|k| k.group = i as usize)));
        ui.on_km_assign(|i| with_app(|a| a.km_assign(i as usize)));
        ui.on_row_toggle(|id| with_app(|a| a.row_toggle(&id)));
        ui.on_row_range(|id, v| with_app(|a| a.row_range(&id, v)));
        ui.on_row_seg(|id, i| with_app(|a| a.row_seg(&id, i as usize)));
        ui.on_row_button(|id| with_app(|a| a.row_button(&id)));
        ui.on_row_chip(|id, i| with_app(|a| a.row_seg(&id, i as usize)));
        ui.on_row_swatch(|id, i| with_app(|a| a.row_swatch(&id, i as usize)));
        ui.on_row_select(|id, i| with_app(|a| a.row_select(&id, i as usize)));
        ui.on_row_edit(|id, t| with_app(|a| a.row_edit(&id, &t)));
        ui.on_profile_activate(|i| with_app(|a| a.activate(i as usize, true)));
        ui.on_profile_edit(|i| with_app(|a| a.profile_edit(i)));
        ui.on_profile_field(|f, t| with_app(|a| a.profile_field(&f, &t)));
        ui.on_profile_delete(|| with_app(|a| a.profile_delete()));
        ui.on_page_action(|i| with_app(|a| a.page_action(i)));
        ui.on_dismiss_ghub(|| {
            with_app(|a| {
                a.st.borrow_mut().ghub_dismissed = true;
                a.refresh();
            })
        });
    }

    // ---------- background bits ----------

    fn schedule_save(&self) {
        self.save_timer.start(TimerMode::SingleShot, Duration::from_millis(800), || {
            with_app(|a| {
                if let Ok(c) = a.cfg.lock() {
                    c.save();
                }
            })
        });
    }

    fn toast(&self, s: impl Into<String>) {
        self.st.borrow_mut().toast = s.into();
        self.refresh();
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_millis(3500), || {
            with_app(|a| {
                a.st.borrow_mut().toast.clear();
                a.refresh();
            })
        });
    }

    fn balloon(&self, title: &str, body: &str, view: Option<&str>) {
        self.st.borrow_mut().balloon_view = view.map(String::from);
        let (t, b) = (title.to_string(), body.to_string());
        tray::update(move |s| s.balloon = Some((t, b)));
    }

    fn import_ghub(&self) {
        let r = {
            let mut c = self.cfg.lock().unwrap();
            let r = crate::ghub::import(&mut c);
            if r.is_ok() {
                for d in self.reg.snapshot() {
                    self.reg.send(&d.key, Cmd::Apply(c.device_settings(&d.key)));
                }
            }
            r
        };
        self.st.borrow_mut().ghub_import = match &r {
            Ok(lines) => format!("Imported into Default: {}.", lines.join(" · ")),
            Err(e) => e.clone(),
        };
        if r.is_ok() {
            self.schedule_save();
            self.toast("Imported from G HUB");
        }
        self.refresh();
    }

    fn check_ghub(&self) {
        let on = winsys::process_running(&winsys::GHUB);
        let changed = {
            let mut st = self.st.borrow_mut();
            let c = st.ghub != on;
            st.ghub = on;
            c
        };
        if changed {
            self.refresh();
        }
    }

    fn tray_event(self: &Rc<Self>, e: tray::Event) {
        match e {
            tray::Event::Open => self.show(),
            tray::Event::Quit => self.quit(),
            tray::Event::Profile(i) => self.activate(i, true),
            tray::Event::CheckUpdates => self.check_updates(true),
            tray::Event::Foreground(exe) => self.foreground(exe),
            tray::Event::BalloonClick => {
                let v = self.st.borrow_mut().balloon_view.take();
                self.show();
                if let Some(v) = v {
                    self.nav(&v);
                }
            }
            tray::Event::ThemeChanged => self.apply_theme(),
            tray::Event::DevicesChanged => {}
        }
    }

    // ---------- profiles ----------

    fn foreground(&self, exe: String) {
        let target = {
            let c = self.cfg.lock().unwrap();
            let mut st = self.st.borrow_mut();
            st.last_fg = exe.clone();
            if !c.app.auto_switch || SHELL.contains(&exe.as_str()) {
                return;
            }
            match c.profiles.iter().position(|p| p.apps.iter().any(|a| a.eq_ignore_ascii_case(&exe))) {
                Some(i) if c.profiles[i].name != c.app.active_profile => Some((i, true)),
                Some(_) => None,
                None if st.auto => c.profiles.iter().position(|p| p.name == st.manual_profile).map(|i| (i, false)),
                None => None,
            }
        };
        if let Some((i, auto)) = target {
            self.switch_profile(i, auto);
            self.st.borrow_mut().auto = auto;
        }
    }

    fn activate(&self, i: usize, manual: bool) {
        if manual {
            let mut st = self.st.borrow_mut();
            st.auto = false;
            if let Some(p) = self.cfg.lock().unwrap().profiles.get(i) {
                st.manual_profile = p.name.clone();
            }
        }
        self.switch_profile(i, false);
        if manual {
            let n = self.cfg.lock().unwrap().app.active_profile.clone();
            self.toast(format!("Profile: {n}"));
        }
    }

    fn switch_profile(&self, i: usize, auto: bool) {
        let (name, toast) = {
            let mut c = self.cfg.lock().unwrap();
            let Some(p) = c.profiles.get(i) else { return };
            let name = p.name.clone();
            if c.app.active_profile == name {
                return;
            }
            c.app.active_profile = name.clone();
            for d in self.reg.snapshot() {
                self.reg.send(&d.key, Cmd::Apply(c.device_settings(&d.key)));
            }
            (name, c.app.switch_toast)
        };
        self.apply_windows();
        self.schedule_save();
        if auto && toast {
            self.balloon(&format!("Profile: {name}"), "Switched for the app in front.", Some("profiles"));
        }
        self.refresh();
    }

    fn apply_windows(&self) {
        let want = self.cfg.lock().unwrap().windows_settings();
        let cur = winsys::read_input();
        for (k, v) in want {
            if let Some(v) = v.int() {
                if winsys::input_value(&cur, &k) != v {
                    winsys::set_input(&k, v);
                }
            }
        }
    }

    fn profile_edit(&self, i: i32) {
        {
            let mut st = self.st.borrow_mut();
            if st.editing == i {
                st.editing = -1;
            } else {
                let c = self.cfg.lock().unwrap();
                if let Some(p) = c.profiles.get(i as usize) {
                    st.editing = i;
                    st.edit_name = p.name.clone();
                    st.edit_apps = p.apps.join("  ");
                }
            }
        }
        self.refresh();
    }

    fn profile_field(&self, f: &str, t: &str) {
        let i = self.st.borrow().editing;
        if i < 0 {
            return;
        }
        let i = i as usize;
        let mut msg = None;
        {
            let mut c = self.cfg.lock().unwrap();
            if i >= c.profiles.len() {
                return;
            }
            match f {
                "name" => {
                    self.st.borrow_mut().edit_name = t.to_string();
                    let n = t.trim();
                    if !n.is_empty() && !c.profiles.iter().enumerate().any(|(j, p)| j != i && p.name == n) {
                        let old = std::mem::replace(&mut c.profiles[i].name, n.to_string());
                        if c.app.active_profile == old {
                            c.app.active_profile = n.to_string();
                        }
                        let mut st = self.st.borrow_mut();
                        if st.manual_profile == old {
                            st.manual_profile = n.to_string();
                        }
                    }
                }
                "apps" => {
                    self.st.borrow_mut().edit_apps = t.to_string();
                    c.profiles[i].apps = t.split([' ', ',', ';']).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
                }
                "app-front" => {
                    let fg = self.st.borrow().last_fg.clone();
                    if fg.is_empty() {
                        msg = Some("Switch to the app once, then come back here.".to_string());
                    } else if !c.profiles[i].apps.contains(&fg) {
                        c.profiles[i].apps.push(fg.clone());
                        self.st.borrow_mut().edit_apps = c.profiles[i].apps.join("  ");
                        msg = Some(format!("Linked {fg}"));
                    }
                }
                _ => {}
            }
        }
        self.schedule_save();
        match msg {
            Some(m) => self.toast(m),
            None => self.refresh(),
        }
    }

    fn profile_delete(&self) {
        let i = self.st.borrow().editing;
        if i <= 0 {
            return;
        }
        let was_active = {
            let mut c = self.cfg.lock().unwrap();
            if i as usize >= c.profiles.len() {
                return;
            }
            let p = c.profiles.remove(i as usize);
            p.name == c.app.active_profile
        };
        self.st.borrow_mut().editing = -1;
        if was_active {
            self.cfg.lock().unwrap().app.active_profile.clear();
            self.switch_profile(0, false);
        }
        self.schedule_save();
        self.refresh();
    }

    fn new_profile(&self) {
        let i = {
            let mut c = self.cfg.lock().unwrap();
            let mut n = c.profiles.len();
            let name = loop {
                let s = format!("Profile {n}");
                if !c.profiles.iter().any(|p| p.name == s) {
                    break s;
                }
                n += 1;
            };
            c.profiles.push(crate::config::Profile { name, ..Default::default() });
            c.profiles.len() - 1
        };
        self.schedule_save();
        self.st.borrow_mut().editing = -1;
        self.profile_edit(i as i32);
    }

    // ---------- navigation ----------

    fn nav(&self, id: &str) {
        {
            let mut st = self.st.borrow_mut();
            st.view = id.to_string();
            st.editing = -1;
            st.dfu_confirm = None;
        }
        if let Some(ui) = self.ui() {
            ui.set_scroll_y(0.0);
        }
        self.refresh();
    }

    fn pick_tab(&self, i: i32) {
        if let Some(d) = self.cur_dev() {
            self.st.borrow_mut().tabs.insert(d.key.clone(), i.max(0) as usize);
            self.st.borrow_mut().dfu_confirm = None;
            if let Some(ui) = self.ui() {
                ui.set_scroll_y(0.0);
            }
            self.refresh();
        }
    }

    fn cur_dev(&self) -> Option<DevState> {
        let devs = self.reg.snapshot();
        let view = eff_view(&self.st.borrow().view, &devs);
        devs.into_iter().find(|d| d.key == view)
    }

    fn cur_tab(&self, d: &DevState) -> &'static str {
        let t = tabs_for(d);
        let i = self.st.borrow().tabs.get(&d.key).copied().unwrap_or(0).min(t.len() - 1);
        t[i]
    }

    // ---------- device settings ----------

    fn dev_set(&self, k: &str, v: Value) {
        if let Some(d) = self.cur_dev() {
            self.set_dev(&d, k, v);
        }
    }

    fn set_dev(&self, d: &DevState, k: &str, v: Value) {
        if in_profile(d, k) {
            let mut c = self.cfg.lock().unwrap();
            if c.active().name != c.profiles[0].name && !c.profiles[0].devices.get(&d.key).is_some_and(|s| s.contains_key(k)) {
                if let Some(cur) = dev_value(d, k) {
                    c.profiles[0].devices.entry(d.key.clone()).or_default().insert(k.into(), cur);
                }
            }
            c.active_mut().devices.entry(d.key.clone()).or_default().insert(k.into(), v.clone());
            drop(c);
            self.schedule_save();
        }
        self.reg.send(&d.key, Cmd::Set(k.into(), v));
    }

    /// Analog writes reread the whole profile, so coalesce slider drags.
    fn set_dev_later(&self, d: &DevState, k: &str, v: Value) {
        {
            let mut st = self.st.borrow_mut();
            st.pending.retain(|p| !(p.0 == d.key && p.1 == k));
            st.pending.push((d.key.clone(), k.to_string(), v));
        }
        self.send_timer.start(TimerMode::SingleShot, Duration::from_millis(90), || {
            with_app(|a| {
                let p = std::mem::take(&mut a.st.borrow_mut().pending);
                for (key, k, v) in p {
                    a.reg.send(&key, Cmd::Set(k, v));
                }
            })
        });
    }

    fn hero_set(&self, v: f32) {
        let Some(d) = self.cur_dev() else { return };
        match self.cur_tab(&d) {
            "Sensitivity" => {
                if let Some(m) = &d.mouse {
                    let mut s = m.stages.clone();
                    let step = m.step.max(1) as f32;
                    if let Some(x) = s.get_mut(m.stage) {
                        *x = ((v / step).round() * step).clamp(m.min.max(1) as f32, m.max as f32) as u16;
                    }
                    self.set_dev(&d, "dpi.stages", Value::List(s.iter().map(|&x| x as i64).collect()));
                }
            }
            "Sound" => self.set_volume(Flow::Render, v / 100.0),
            "Microphone" => self.set_volume(Flow::Capture, v / 100.0),
            "Lighting" => {
                if d.keyboard.is_some() {
                    self.set_dev(&d, "rgb.bright", Value::Int((v * 2.55).round() as i64));
                } else {
                    self.light_set(&d, "bright", Value::Int(v.round() as i64));
                }
            }
            "Actuation" => {
                let act = (v * 10.0).round() as i64;
                let ku = self.st.borrow().kb.get(&d.key).cloned().unwrap_or_default();
                if !ku.per_key {
                    self.set_dev_later(&d, "act.all", Value::Int(act));
                } else if let Some(kb) = &d.keyboard {
                    let mut l = vec![act];
                    for &i in &ku.sel {
                        if let Some(k) = kb.layout.get(i) {
                            l.extend([k.row as i64, k.col as i64]);
                        }
                    }
                    if l.len() > 1 {
                        self.set_dev_later(&d, "act.keys", Value::List(l));
                    }
                }
            }
            _ => {}
        }
    }

    fn hero_mode(&self, i: i32) {
        let Some(d) = self.cur_dev() else { return };
        match self.cur_tab(&d) {
            "Sound" => return self.set_mute(Flow::Render, i == 1),
            "Microphone" => return self.set_mute(Flow::Capture, i == 1),
            _ => {}
        }
        self.st.borrow_mut().kb.entry(d.key.clone()).or_default().per_key = i == 1;
        self.refresh();
    }

    /// A DPI typed into the active stage chip.
    fn stage_edit(&self, i: usize, text: &str) {
        let Some(d) = self.cur_dev() else { return };
        let Some(m) = &d.mouse else { return };
        let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
        let Ok(v) = digits.parse::<u32>() else {
            return self.refresh(); // put the old value back
        };
        let step = m.step.max(1) as u32;
        let v = ((v + step / 2) / step * step).clamp(m.min.max(1) as u32, m.max.max(1) as u32);
        let mut s = m.stages.clone();
        if let Some(x) = s.get_mut(i) {
            *x = v as u16;
        }
        if v as u16 != m.stages.get(i).copied().unwrap_or(0) {
            self.set_dev(&d, "dpi.stages", Value::List(s.iter().map(|&x| x as i64).collect()));
        }
        self.refresh();
    }

    fn key_pick(&self, i: usize) {
        let Some(d) = self.cur_dev() else { return };
        let tab = self.cur_tab(&d);
        {
            let mut st = self.st.borrow_mut();
            let ku = st.kb.entry(d.key.clone()).or_default();
            if tab == "Actuation" {
                if !ku.per_key {
                    ku.per_key = true;
                    ku.sel = vec![i];
                } else if let Some(p) = ku.sel.iter().position(|&x| x == i) {
                    ku.sel.remove(p);
                } else {
                    ku.sel.push(i);
                }
            } else {
                ku.km_key = if ku.km_key == Some(i) { None } else { Some(i) };
            }
        }
        self.refresh();
    }

    fn km(&self, f: impl FnOnce(&mut KbUi)) {
        let Some(d) = self.cur_dev() else { return };
        f(self.st.borrow_mut().kb.entry(d.key.clone()).or_default());
        self.refresh();
    }

    fn km_assign(&self, i: usize) {
        let Some(d) = self.cur_dev() else { return };
        let Some(kb) = &d.keyboard else { return };
        let ku = self.st.borrow().kb.get(&d.key).cloned().unwrap_or_default();
        let Some(k) = ku.km_key.and_then(|k| kb.layout.get(k)) else {
            self.toast("Pick a key on the board first.");
            return;
        };
        let layer = ku.layer.unwrap_or(kb.default_layer);
        let Some((_, items)) = groups().get(ku.group) else { return };
        let Some((kc, _)) = items.get(i) else { return };
        self.set_dev(&d, "km", Value::List(vec![layer as i64, k.row as i64, k.col as i64, *kc as i64]));
    }

    fn eq_set(&self, i: usize, v: f32) {
        let Some(d) = self.cur_dev() else { return };
        let Some(eq) = d.headset.as_ref().and_then(|h| h.eq.as_ref()) else { return };
        let mut g: Vec<i64> = eq.gains.iter().map(|&x| x as i64).collect();
        if let Some(x) = g.get_mut(i) {
            *x = v.round() as i64;
        }
        self.set_dev(&d, "eq", Value::List(g));
        self.set_dev(&d, "eq.preset", Value::Str("Custom".into()));
    }

    fn eq_preset(&self, i: usize) {
        let Some(d) = self.cur_dev() else { return };
        let Some(eq) = d.headset.as_ref().and_then(|h| h.eq.as_ref()) else { return };
        let Some((name, p)) = EQ_PRESETS.get(i) else { return };
        let n = eq.gains.len();
        let g: Vec<i64> = (0..n).map(|b| (p[(b * 10 / n.max(1)).min(9)] as i64).clamp(eq.min as i64, eq.max as i64)).collect();
        self.set_dev(&d, "eq", Value::List(g));
        self.set_dev(&d, "eq.preset", Value::Str(name.to_string()));
    }

    // ---------- rows ----------

    fn app_set(&self, f: impl FnOnce(&mut crate::config::App)) {
        f(&mut self.cfg.lock().unwrap().app);
        self.schedule_save();
        self.refresh();
    }

    fn set_win(&self, key: &str, v: i64) {
        let cur = winsys::read_input();
        {
            let mut c = self.cfg.lock().unwrap();
            if c.active().name != c.profiles[0].name && !c.profiles[0].windows.contains_key(key) {
                c.profiles[0].windows.insert(key.into(), Value::Int(winsys::input_value(&cur, key)));
            }
            c.active_mut().windows.insert(key.into(), Value::Int(v));
        }
        winsys::set_input(key, v);
        self.schedule_save();
        self.refresh();
    }

    fn row_toggle(&self, id: &str) {
        if let Some(k) = id.strip_prefix("win.") {
            let cur = winsys::input_value(&winsys::read_input(), k);
            return self.set_win(k, (cur == 0) as i64);
        }
        match id {
            "autostart" => {
                let on = !winsys::autostart_get();
                winsys::autostart_set(on);
                self.app_set(|a| a.autostart = on);
            }
            "start_minimized" => self.app_set(|a| a.start_minimized = !a.start_minimized),
            "close_to_tray" => self.app_set(|a| a.close_to_tray = !a.close_to_tray),
            "auto_switch" => self.app_set(|a| a.auto_switch = !a.auto_switch),
            "switch_toast" => self.app_set(|a| a.switch_toast = !a.switch_toast),
            "ghub_warning" => self.app_set(|a| a.ghub_warning = !a.ghub_warning),
            "check_updates" => self.app_set(|a| a.check_updates = !a.check_updates),
            "auto_drivers" => self.app_set(|a| a.auto_drivers = !a.auto_drivers),
            "hidpp" | "via" => {
                self.app_set(|a| if id == "hidpp" { a.hidpp = !a.hidpp } else { a.via = !a.via });
                let _ = self.mgr.send(Msg::Reload);
            }
            "software_mode" => {
                self.app_set(|a| a.software_mode = !a.software_mode);
                self.reg.broadcast(|_| Some(Cmd::Apply(Default::default())));
            }
            "rt" => {
                if let Some(d) = self.cur_dev() {
                    let on = d.keyboard.as_ref().and_then(|k| k.analog.as_ref()).map(|p| rt_on(&d, p)).unwrap_or(false);
                    self.set_dev(&d, "rt", Value::Bool(!on));
                }
            }
            "voice" => {
                if let Some(d) = self.cur_dev() {
                    let on = d.headset.as_ref().and_then(|h| h.voice).unwrap_or(true);
                    self.set_dev(&d, id, Value::Bool(!on));
                }
            }
            _ => {}
        }
    }

    fn row_range(&self, id: &str, v: f32) {
        if let Some(k) = id.strip_prefix("win.") {
            return self.set_win(k, v.round() as i64);
        }
        match id {
            "low_battery" => self.app_set(|a| a.low_battery = v.round() as i64),
            "rt.press" | "rt.release" => {
                if let Some(d) = self.cur_dev() {
                    self.set_dev_later(&d, id, Value::Int((v * 10.0).round() as i64));
                }
            }
            "rgb.speed" => self.dev_set(id, Value::Int((v * 2.55).round() as i64)),
            "sidetone" => self.dev_set(id, Value::Int(v.round() as i64)),
            _ => {}
        }
    }

    fn row_seg(&self, id: &str, i: usize) {
        if id == "win.rep_delay" {
            return self.set_win("rep_delay", i as i64);
        }
        match id {
            "theme" => {
                self.app_set(|a| a.theme = THEMES.get(i).map(|t| t.0).unwrap_or("dark").into());
                self.apply_theme();
                return;
            }
            "dots" => {
                self.app_set(|a| a.dots = DOTS.get(i).map(|t| t.0).unwrap_or("faint").into());
                self.apply_theme();
                return;
            }
            _ => {}
        }
        let Some(d) = self.cur_dev() else { return };
        match id {
            "rate" => {
                if let Some(&r) = d.mouse.as_ref().and_then(|m| m.rates.get(i)) {
                    self.set_dev(&d, "rate", Value::Int(r as i64));
                }
            }
            "dpi.count" => {
                if let Some(m) = &d.mouse {
                    let n = i + 1;
                    let mut s = m.stages.clone();
                    let step = m.step.max(1);
                    while s.len() < n {
                        let last = *s.last().unwrap_or(&400);
                        s.push(((last as u32 * 2).min(m.max as u32) as u16 / step) * step);
                    }
                    s.truncate(n);
                    self.set_dev(&d, "dpi.stages", Value::List(s.iter().map(|&x| x as i64).collect()));
                    if m.stage >= n {
                        self.set_dev(&d, "dpi.stage", Value::Int(n as i64 - 1));
                    }
                }
            }
            "software" => self.set_dev(&d, "software", Value::Bool(i == 0)),
            "light.zone" => {
                self.st.borrow_mut().light_zone.insert(d.key.clone(), i);
                self.refresh();
            }
            "light.effect" => {
                // the list the tab shows: shared by every zone, or the zone's own
                let t = self.light_targets(&d);
                let list = d.light.as_ref().map(|l| if t.len() == 1 { l.per[t[0]].effects.clone() } else { l.effects.clone() }).unwrap_or_default();
                if let Some(e) = list.get(i) {
                    self.light_set(&d, "effect", Value::Str(e.clone()));
                }
            }
            "socd" => {
                if let Some((t, _)) = SOCD.get(i) {
                    self.set_dev(&d, "socd", Value::Int(*t as i64));
                }
            }
            "slot" => self.set_dev(&d, "slot", Value::Int(i as i64)),
            _ => {}
        }
    }

    fn row_swatch(&self, id: &str, i: usize) {
        match id {
            "accent" => {
                self.app_set(|a| a.accent = ACCENTS.get(i).map(|x| x.0).unwrap_or("mono").into());
                self.apply_theme();
            }
            "light.color" => {
                if let (Some(c), Some(d)) = (LOGI_COLORS.get(i), self.cur_dev()) {
                    self.light_set(&d, "color", Value::Str(format!("{c:06X}")));
                    // picking a color for a zone that's off means the user wants light
                    for z in self.light_targets(&d) {
                        if d.light.as_ref().and_then(|l| l.per.get(z)).is_some_and(|x| x.effect.is_empty() || x.effect == "Off") {
                            self.set_dev(&d, &format!("light.{}.effect", z + 1), Value::Str("Static".into()));
                        }
                    }
                }
            }
            "rgb.color" => {
                if let Some(&(h, s)) = KB_COLORS.get(i) {
                    self.dev_set("rgb.hue", Value::Int(h as i64));
                    self.dev_set("rgb.sat", Value::Int(s as i64));
                }
            }
            _ => {}
        }
    }

    fn row_select(&self, id: &str, i: usize) {
        if id.starts_with("button.") {
            if let Some(a) = drv_hidpp::BUTTON_ACTIONS.get(i) {
                self.dev_set(id, Value::Str(a.to_string()));
            }
        } else if id.starts_with("key.") {
            if let Some(a) = drv_hidpp::HEADSET_ACTIONS.get(i) {
                self.dev_set(id, Value::Str(a.to_string()));
            }
        } else if id == "rgb.effect" {
            self.dev_set(id, Value::Int(i as i64));
        } else if let Some(t) = id.strip_prefix("sleep.") {
            let Some(d) = self.cur_dev() else { return };
            if let Some(s) = d.timers.iter().find(|x| x.id == t).and_then(|x| x.options().get(i).copied()) {
                self.set_dev(&d, id, Value::Int(s as i64));
            }
        }
    }

    fn row_edit(&self, id: &str, t: &str) {
        if id == "update_url" {
            let t = t.trim().to_string();
            self.cfg.lock().unwrap().app.update_url = t;
            self.schedule_save();
        }
    }

    fn row_button(self: &Rc<Self>, id: &str) {
        match id {
            "upd.check" => self.check_updates(true),
            "test.reset" => self.dev_set("test.reset", Value::Bool(true)),
            "pad.rumble" => self.dev_set("pad.rumble", Value::Bool(true)),
            "upd.app" => {
                let url = self.st.borrow().found.as_ref().and_then(|f| f.app.as_ref()).map(|a| a.url.clone());
                if let Some(u) = url.filter(|u| u.starts_with("https://")) {
                    winsys::open(&u);
                }
            }
            "open.spatial" => winsys::open("ms-settings:sound"),
            "ghub.import" => self.import_ghub(),
            "report.save" => self.save_report(),
            "open.config" => {
                let _ = std::fs::create_dir_all(crate::config::dir());
                winsys::open(&crate::config::dir().display().to_string());
            }
            "fw.open" => {
                if let Some(u) = self.cur_dev().and_then(|d| d.desc.as_ref().and_then(|x| x.firmware.clone())) {
                    if u.starts_with("https://") {
                        winsys::open(&u);
                    }
                }
            }
            _ => {
                if let Some(i) = id.strip_prefix("upd.drv.").and_then(|n| n.parse::<usize>().ok()) {
                    self.install_driver(i);
                } else if let Some(i) = id.strip_prefix("upd.fw.").and_then(|n| n.parse::<usize>().ok()) {
                    self.firmware_update(i);
                } else if id == "dfu.flash" {
                    self.dfu_flash();
                } else if let Some(i) = id.strip_prefix("dfu.get.").and_then(|n| n.parse::<usize>().ok()) {
                    self.fetch_package(i);
                }
            }
        }
    }

    fn page_action(&self, i: i32) {
        let view = self.st.borrow().view.clone();
        match (view.as_str(), i) {
            ("profiles", 0) => self.new_profile(),
            ("windows", 0) => winsys::open("ms-settings:mousetouchpad"),
            _ => {}
        }
    }

    // ---------- updates ----------

    fn maybe_check_updates(&self) {
        let due = {
            let c = self.cfg.lock().unwrap();
            c.app.check_updates && winsys::now_secs().saturating_sub(c.app.last_update_check) > 86_400
        };
        if due {
            self.check_updates(false);
        }
    }

    /// A device Stipple has no file for was plugged in: look in the update
    /// list right away (once a week per device), and updates_done installs
    /// what it finds.
    fn lookup_new_devices(&self, devs: &[DevState]) {
        let mut want: Vec<String> = devs.iter().filter(|d| d.desc.is_none()).map(|d| format!("{:04X}:{:04X}", d.vid, d.pid)).collect();
        want.extend(self.reg.plain.lock().unwrap().iter().map(|p| format!("{:04X}:{:04X}", p.vid, p.pid)));
        if want.is_empty() {
            return;
        }
        let now = winsys::now_secs();
        let fresh = {
            let mut c = self.cfg.lock().unwrap();
            if !c.app.check_updates || !c.app.auto_drivers {
                return;
            }
            let mut fresh = false;
            for k in want {
                if c.app.driver_lookups.get(&k).is_none_or(|&t| now.saturating_sub(t) > 7 * 86_400) {
                    c.app.driver_lookups.insert(k, now);
                    fresh = true;
                }
            }
            fresh
        };
        if fresh {
            self.schedule_save();
            if self.st.borrow().checking {
                self.st.borrow_mut().recheck = true;
            } else {
                self.check_updates(false);
            }
        }
    }

    fn check_updates(&self, manual: bool) {
        let url = updates::source(&self.cfg.lock().unwrap().app.update_url).to_string();
        {
            let mut st = self.st.borrow_mut();
            if st.checking {
                return;
            }
            st.checking = true;
            st.recheck = false;
        }
        // every connected device: firmware checks, and device files for hardware without one
        let mut devices: Vec<(String, String, String)> = self.reg.snapshot().iter().map(|d| (format!("{:04X}:{:04X}", d.vid, d.pid), d.name.clone(), d.firmware.clone())).collect();
        devices.extend(self.reg.plain.lock().unwrap().iter().map(|p| (format!("{:04X}:{:04X}", p.vid, p.pid), p.name.clone(), updates::usb_rev(p.release))));
        std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || {
                let r = updates::check(&url, &devices);
                let _ = slint::invoke_from_event_loop(move || with_app(|a| a.updates_done(r, manual)));
            })
            .ok();
        self.refresh();
    }

    fn show_settings_or_toast(&self, msg: &str) {
        if self.ui.borrow().is_some() {
            self.toast(msg);
        } else {
            self.balloon("Stipple", msg, Some("settings"));
        }
    }

    /// Writes the device report on its own thread (the probe takes a few
    /// seconds) and shows the file in Explorer.
    fn save_report(&self) {
        {
            let mut st = self.st.borrow_mut();
            if st.reporting {
                return;
            }
            st.reporting = true;
            st.report = "Asking every device about itself…".into();
        }
        self.refresh();
        let started = std::thread::Builder::new().name("report".into()).spawn(|| {
            let path = crate::probe::report_path();
            let r = crate::probe::save_report(&path).map(|_| path);
            let _ = slint::invoke_from_event_loop(move || with_app(|a| a.report_done(r)));
        });
        if let Err(e) = started {
            self.report_done(Err(e.to_string()));
        }
    }

    fn report_done(&self, r: Result<std::path::PathBuf, String>) {
        {
            let mut st = self.st.borrow_mut();
            st.reporting = false;
            st.report = match &r {
                Ok(p) => format!("Saved as {}. Attach it to an issue on GitHub (github.com/Yassan01/stipple) to ask for a device.", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                Err(e) => format!("Couldn't save it: {e}"),
            };
        }
        if let Ok(p) = &r {
            winsys::show_in_folder(p);
        }
        self.refresh();
    }

    fn updates_done(&self, r: Result<updates::Found, String>, manual: bool) {
        self.st.borrow_mut().checking = false;
        if std::mem::take(&mut self.st.borrow_mut().recheck) {
            // a device arrived while this check ran
            self.check_updates(false);
        }
        match r {
            Ok(mut f) => {
                let auto = {
                    let mut c = self.cfg.lock().unwrap();
                    c.app.last_update_check = winsys::now_secs();
                    c.app.auto_drivers
                };
                self.schedule_save();
                // device files go in by themselves; the rest is announced
                if auto {
                    for (d, name, _) in std::mem::take(&mut f.drivers) {
                        self.install_now(d, name, true);
                    }
                }
                live_versions(&mut f, &self.reg.snapshot());
                let lines = update_lines(&f);
                let sig = lines.join("|");
                let n = f.count();
                let new = {
                    let mut st = self.st.borrow_mut();
                    st.update_status = if n == 0 { "Up to date".into() } else { format!("{n} update{} available", if n == 1 { "" } else { "s" }) };
                    st.found = Some(f);
                    let new = n > 0 && st.notified != sig;
                    if new {
                        st.notified = sig;
                    }
                    new
                };
                if new {
                    let title = if n == 1 { "Update available".to_string() } else { format!("{n} updates available") };
                    self.balloon(&title, &lines.join("\n"), Some("settings"));
                } else if manual && n == 0 {
                    self.show_settings_or_toast("Everything is up to date.");
                }
            }
            Err(e) => {
                self.st.borrow_mut().update_status = e.clone();
                if manual {
                    self.show_settings_or_toast(&e);
                }
            }
        }
        self.refresh();
    }

    /// A device reads its firmware version when it wakes, which can be after
    /// the update check (a sleeping wireless mouse). Keep the firmware rows on
    /// the live version, and announce a newer one once it's known.
    fn fw_live(&self, devs: &[DevState]) {
        let (lines, n) = {
            let mut st = self.st.borrow_mut();
            let Some(f) = st.found.as_mut() else { return };
            let (changed, newly) = live_versions(f, devs);
            if !changed {
                return;
            }
            let n = f.count();
            let lines = update_lines(f);
            st.update_status = if n == 0 { "Up to date".into() } else { format!("{n} update{} available", if n == 1 { "" } else { "s" }) };
            let sig = lines.join("|");
            if !newly || st.notified == sig {
                return;
            }
            st.notified = sig;
            (lines, n)
        };
        let title = if n == 1 { "Update available".to_string() } else { format!("{n} updates available") };
        self.balloon(&title, &lines.join("\n"), Some("settings"));
    }

    /// The firmware button: starts the maker's updater (after checking it),
    /// or opens the web updater or download page.
    fn firmware_update(&self, i: usize) {
        let Some(x) = self.st.borrow().found.as_ref().and_then(|f| f.firmware.get(i).cloned()) else { return };
        let url = x.fw.url.trim().to_string();
        match x.fw.method() {
            updates::Method::Web if url.starts_with("https://") => winsys::open_webhid(&url),
            updates::Method::App | updates::Method::Page if url.starts_with("https://") => winsys::open(&url),
            updates::Method::Tool => self.run_tool(x),
            _ => {}
        }
    }

    /// Downloads the maker's updater, checks it, lets go of the maker's
    /// devices and runs it; picks them up again once it closes.
    fn run_tool(&self, x: updates::FwFound) {
        if self.st.borrow().fw_job.is_some() {
            self.toast("A firmware update is already running.");
            return;
        }
        self.st.borrow_mut().fw_job = Some((x.dev.clone(), "Downloading the updater…".into()));
        self.refresh();
        let (reg, mgr) = (self.reg.clone(), self.mgr.clone());
        std::thread::Builder::new()
            .name("firmware".into())
            .spawn(move || {
                let say = |s: String| {
                    let _ = slint::invoke_from_event_loop(move || with_app(|a| a.fw_status(s)));
                };
                let r = updates::fetch_tool(&x.fw, &|p| say(format!("Downloading the updater… {p} %"))).and_then(|tool| {
                    crate::trace!("firmware: {} checked, signed by {}", tool.path.display(), tool.signer);
                    let vids = x.fw.vids();
                    reg.paused.lock().unwrap().extend(&vids);
                    let _ = mgr.send(Msg::Rescan);
                    say(format!("Signed by {}. Stipple lets go of the device while the updater runs.", tool.signer));
                    // the device threads hand the hardware back before the updater looks for it
                    std::thread::sleep(Duration::from_millis(1800));
                    let r = winsys::run_and_wait(&tool.path, &x.fw.args);
                    drop(tool);
                    reg.paused.lock().unwrap().retain(|v| !vids.contains(v));
                    let _ = mgr.send(Msg::Rescan);
                    r
                });
                let _ = slint::invoke_from_event_loop(move || with_app(|a| a.fw_done(&x.name, r)));
            })
            .ok();
    }

    fn fw_status(&self, s: String) {
        if let Some(j) = self.st.borrow_mut().fw_job.as_mut() {
            j.1 = s;
        }
        self.refresh();
    }

    fn fw_done(&self, name: &str, r: Result<u32, String>) {
        self.st.borrow_mut().fw_job = None;
        match r {
            Ok(_) => {
                self.toast(format!("{name}: the updater closed. Stipple has the device again."));
                // the device reports its new version once it's back
                Timer::single_shot(Duration::from_secs(10), || with_app(|a| a.check_updates(false)));
            }
            Err(e) => self.toast(format!("{name}: {e}")),
        }
        self.refresh();
    }

    fn install_driver(&self, i: usize) {
        let Some((d, name, _)) = self.st.borrow().found.as_ref().and_then(|f| f.drivers.get(i).cloned()) else { return };
        self.install_now(d, name, false);
    }

    /// Downloads, checks and installs one device file; `auto` when nobody
    /// clicked Install (a new device, or an update to an installed file).
    fn install_now(&self, d: updates::Driver, name: String, auto: bool) {
        if !auto {
            self.toast(format!("Installing {name} driver…"));
        }
        std::thread::Builder::new()
            .name("install".into())
            .spawn(move || {
                let r = updates::install(&d);
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(|a| {
                        match r {
                            Ok(()) => {
                                {
                                    let mut st = a.st.borrow_mut();
                                    let n = st.found.as_mut().map(|f| {
                                        f.drivers.retain(|x| x.0.id != d.id);
                                        f.count()
                                    });
                                    if let Some(n) = n {
                                        st.update_status = if n == 0 { "Up to date".into() } else { format!("{n} update{} available", if n == 1 { "" } else { "s" }) };
                                    }
                                }
                                let _ = a.mgr.send(Msg::Reload);
                                if auto {
                                    a.balloon("Device file installed", &format!("{name}: driver v{} from the update list", d.version), None);
                                } else {
                                    a.toast(format!("{name} driver v{} installed", d.version));
                                }
                            }
                            Err(e) if auto => a.balloon("Device file not installed", &format!("{name}: {e}"), Some("settings")),
                            Err(e) => a.toast(e),
                        }
                    })
                });
            })
            .ok();
    }

    // ---------- refresh ----------

    fn refresh(&self) {
        let devs = self.reg.snapshot();
        if self.reg.dirty.swap(false, Ordering::Relaxed) {
            self.schedule_save();
        }
        self.alerts(&devs);
        self.lookup_new_devices(&devs);
        self.fw_live(&devs);
        self.tray_state(&devs);
        let Some(ui) = self.ui() else { return };
        self.audio_page.set(None);
        let was_testing = self.test_page.borrow_mut().take();
        let page = self.build(&devs);
        self.render(&ui, &devs, page);
        // the key test reads keys only while its page is open
        let testing = self.test_page.borrow().clone();
        if let Some(k) = &testing {
            if was_testing.as_ref() != Some(k) {
                self.reg.send(k, Cmd::Test);
            }
            if !self.test_timer.running() {
                self.test_timer.start(TimerMode::Repeated, Duration::from_millis(800), || {
                    with_app(|a| {
                        if let Some(k) = a.test_page.borrow().clone() {
                            a.reg.send(&k, Cmd::Test);
                        }
                    })
                });
            }
        } else if self.test_timer.running() {
            self.test_timer.stop();
        }
        // follow volume changes made elsewhere (headset wheel, Windows flyout)
        // only while a sound page is on screen
        let on = self.audio_page.get().is_some();
        if on && !self.audio_timer.running() {
            self.audio_timer.start(TimerMode::Repeated, Duration::from_secs(1), || with_app(|a| a.audio_tick()));
        } else if !on && self.audio_timer.running() {
            self.audio_timer.stop();
        }
    }

    // ---------- Windows audio ----------

    /// Runs `f` on the Windows sound endpoint of headset `d`. A stale endpoint
    /// (unplugged, driver reset) is dropped and looked up again next time.
    fn with_endpoint<R>(&self, d: &DevState, flow: Flow, f: impl FnOnce(&audio::Endpoint) -> Option<R>) -> Option<R> {
        let key = (d.key.clone(), flow);
        let mut m = self.audio.borrow_mut();
        if !m.contains_key(&key) {
            let e = audio::find(flow, &audio::hint(&d.name))?;
            m.insert(key.clone(), e);
        }
        let r = f(m.get(&key)?);
        if r.is_none() {
            m.remove(&key);
        }
        r
    }

    /// (endpoint name, volume 0..1, muted)
    fn audio_now(&self, d: &DevState, flow: Flow) -> Option<(String, f32, bool)> {
        self.with_endpoint(d, flow, |e| Some((e.name.clone(), e.volume()?, e.muted()?)))
    }

    fn audio_tick(&self) {
        let (Some(flow), Some(d)) = (self.audio_page.get(), self.cur_dev()) else { return };
        let now = self.audio_now(&d, flow).map(|a| ((a.1 * 100.0).round(), a.2));
        if now != self.audio_seen.get() {
            self.refresh();
        }
    }

    fn set_volume(&self, flow: Flow, v: f32) {
        let Some(d) = self.cur_dev() else { return };
        self.with_endpoint(&d, flow, |e| {
            // moving the slider unmutes, like Windows' own volume flyout
            if v > 0.0 && e.muted() == Some(true) {
                e.set_muted(false);
            }
            e.set_volume(v).then_some(())
        });
        self.refresh();
    }

    fn set_mute(&self, flow: Flow, on: bool) {
        let Some(d) = self.cur_dev() else { return };
        self.with_endpoint(&d, flow, |e| e.set_muted(on).then_some(()));
        self.refresh();
    }

    fn alerts(&self, devs: &[DevState]) {
        let low = self.cfg.lock().unwrap().app.low_battery.clamp(0, 100) as u8;
        let mut fire = Vec::new();
        {
            let mut st = self.st.borrow_mut();
            for d in devs {
                let Some(b) = d.battery else { continue };
                if b.charging || b.pct > low.saturating_add(3) {
                    st.warned.remove(&d.key);
                } else if d.online && b.pct <= low && st.warned.insert(d.key.clone()) {
                    fire.push((d.name.clone(), b.pct, d.key.clone()));
                }
            }
        }
        for (name, pct, key) in fire {
            self.balloon(&format!("{name} battery low"), &format!("{pct} % left."), Some(&key));
        }
    }

    fn tray_state(&self, devs: &[DevState]) {
        let c = self.cfg.lock().unwrap();
        let profiles: Vec<String> = c.profiles.iter().map(|p| p.name.clone()).collect();
        let active = c.profiles.iter().position(|p| p.name == c.app.active_profile).unwrap_or(0);
        drop(c);
        let mut tip = String::from("Stipple");
        let mut lines = Vec::new();
        for d in devs {
            match (d.battery, d.online) {
                (Some(b), true) => {
                    tip += &format!("\n{}  {} %{}", d.name, b.pct, if b.charging { " ⚡" } else { "" });
                    lines.push(format!("{}   {} %{}", d.name, b.pct, if b.charging { ", charging" } else { "" }));
                }
                (_, false) if !d.limited => lines.push(format!("{}   offline", d.name)),
                _ => {}
            }
        }
        tray::update(move |s| {
            s.tip = tip;
            s.lines = lines;
            s.profiles = profiles;
            s.active = active;
            s.hotkeys = true;
        });
    }

    fn build(&self, devs: &[DevState]) -> Page {
        let mut st = self.st.borrow_mut();
        let mut p = Page::default();
        let view = eff_view(&st.view, devs);
        match view.as_str() {
            "other" => self.page_other(&st, &mut p),
            "profiles" => self.page_profiles(&mut st, devs, &mut p),
            "windows" => self.page_windows(&mut p),
            "settings" => self.page_settings(&st, &mut p),
            "" if devs.is_empty() => {
                p.crumb = ("Stipple".into(), "Devices".into());
                p.title = Some(("Devices".into(), "Looking for devices… Stipple talks to Logitech (HID++) devices and VIA keyboards directly. Everything else is listed under Other devices.".into(), vec![]));
            }
            _ => {
                let d = devs.iter().find(|d| d.key == view).unwrap_or(&devs[0]);
                self.page_device(&mut st, d, &mut p);
            }
        }
        p
    }

    fn render(&self, ui: &MainWindow, devs: &[DevState], p: Page) {
        let pal = self.pal();
        let (st_view, badge, ghub, editing, edit_name, edit_apps, toast) = {
            let st = self.st.borrow();
            let c = self.cfg.lock().unwrap();
            let view = eff_view(&st.view, devs);
            (view, st.found.as_ref().is_some_and(|f| f.count() > 0), st.ghub && !st.ghub_dismissed && c.app.ghub_warning, st.editing, st.edit_name.clone(), st.edit_apps.clone(), st.toast.clone())
        };
        let profile = self.cfg.lock().unwrap().app.active_profile.clone();
        sync(
            &self.m.devices,
            devs.iter()
                .map(|d| NavDev {
                    id: ss(&d.key),
                    name: ss(&d.name),
                    link: ss(&d.link),
                    bat: d.battery.map(|b| b.pct as i32).filter(|_| d.online).unwrap_or(-1),
                    charging: d.battery.is_some_and(|b| b.charging),
                    online: d.online || d.limited,
                })
                .collect(),
        );
        put!(ui, get_view, set_view, ss(&st_view));
        put!(ui, get_settings_badge, set_settings_badge, badge);
        put!(ui, get_show_ghub, set_show_ghub, ghub);
        put!(ui, get_profile_name, set_profile_name, ss(&profile));
        put!(ui, get_crumb_a, set_crumb_a, ss(&p.crumb.0));
        put!(ui, get_crumb_b, set_crumb_b, ss(&p.crumb.1));
        put!(ui, get_toast, set_toast, ss(&toast));

        // header
        put!(ui, get_is_device, set_is_device, p.head.is_some());
        if let Some(h) = &p.head {
            put!(ui, get_dev_name, set_dev_name, ss(&h.name));
            sync(&self.m.meta, h.meta.iter().map(ss).collect());
            put!(ui, get_dev_bat, set_dev_bat, h.bat);
            put!(ui, get_dev_charging, set_dev_charging, h.charging);
            put!(ui, get_dev_status, set_dev_status, ss(&h.status));
        }
        sync(&self.m.tabs, p.tabs.iter().map(ss).collect());
        put!(ui, get_tab, set_tab, p.tab);
        put!(ui, get_is_page, set_is_page, p.title.is_some());
        if let Some((t, s, a)) = &p.title {
            put!(ui, get_page_title, set_page_title, ss(t));
            put!(ui, get_page_sub, set_page_sub, ss(s));
            sync(&self.m.actions, a.iter().map(ss).collect());
        } else {
            sync(&self.m.actions, vec![]);
        }

        // hero
        let hero = match p.hero {
            Some(h) => HeroData {
                show: true,
                label: ss(&h.label),
                value: h.value,
                min: h.min,
                max: h.max,
                step: h.step,
                log: h.log,
                decimals: h.decimals,
                unit: ss(&h.unit),
                note: ss(&h.note),
                interactive: h.interactive,
                dots: h.dots,
                marks: cached(&self.lists.f, "hero.marks", h.marks),
                scale: cached(&self.lists.s, "hero.scale", h.scale.iter().map(ss).collect()),
                modes: cached(&self.lists.s, "hero.modes", h.modes.iter().map(ss).collect()),
                mode: h.mode,
                warn: h.warn,
                text: SharedString::new(),
            },
            None => HeroData::default(),
        };
        put!(ui, get_hero, set_hero, hero);
        sync(&self.m.stages, p.stages.iter().map(ss).collect());
        put!(ui, get_stage, set_stage, p.stage);
        put!(ui, get_stage_note, set_stage_note, ss(&p.stage_note));
        put!(ui, get_stage_editable, set_stage_editable, p.stage_editable);
        sync(&self.m.dots, p.dots);

        // equalizer
        let eq = match p.eq {
            Some(e) => {
                sync(&self.m.bands, e.bands);
                EqData {
                    show: true,
                    bands: ModelRc::from(self.m.bands.clone()),
                    max: e.max,
                    curve: ss(&e.curve),
                    fill: ss(&e.fill),
                    presets: cached(&self.lists.s, "eq.presets", EQ_PRESETS.iter().map(|p| ss(p.0)).chain([ss("Custom")]).collect()),
                    preset: e.preset,
                    note: ss(&e.note),
                }
            }
            None => EqData::default(),
        };
        put!(ui, get_eq, set_eq, eq);

        // keyboard
        let kb = match p.kb {
            Some(k) => {
                sync(&self.m.keys, k.keys);
                let legend: Vec<Color> = (0..6).map(|i| heat(&pal, 39 - i * 7).0).collect();
                KbData { show: true, w: k.w, h: k.h, legend: k.legend, legend_colors: cached(&self.lists.c, "kb.legend", legend), note: ss(&k.note) }
            }
            None => {
                sync(&self.m.keys, vec![]);
                KbData::default()
            }
        };
        put!(ui, get_kb, set_kb, kb);
        let km = match p.km {
            Some(k) => KeymapData {
                show: true,
                layers: cached(&self.lists.s, "km.layers", k.layers.iter().map(ss).collect()),
                layer: k.layer,
                from: ss(&k.from),
                to: ss(&k.to),
                groups: cached(&self.lists.s, "km.groups", k.groups.iter().map(ss).collect()),
                group: k.group,
                items: cached(&self.lists.s, "km.items", k.items.iter().map(ss).collect()),
                item: k.item,
            },
            None => KeymapData::default(),
        };
        put!(ui, get_km, set_km, km);

        // profiles
        sync(&self.m.profiles, p.profiles);
        put!(ui, get_editing, set_editing, editing);
        put!(ui, get_edit_name, set_edit_name, ss(&edit_name));
        put!(ui, get_edit_apps, set_edit_apps, ss(&edit_apps));

        // sections
        let secs: Vec<SectionData> = p
            .sections
            .into_iter()
            .enumerate()
            .map(|(i, (title, rows))| {
                let rows: Vec<RowData> = rows.into_iter().map(|r| self.row_data(r)).collect();
                let mut cache = self.m.rows.borrow_mut();
                while cache.len() <= i {
                    cache.push(Rc::new(VecModel::default()));
                }
                sync(&cache[i], rows);
                SectionData { title: ss(&title), rows: ModelRc::from(cache[i].clone()) }
            })
            .collect();
        sync(&self.m.sections, secs);
    }

    fn row_data(&self, r: Row) -> RowData {
        RowData {
            opts: cached(&self.lists.s, &format!("row:{}:opts", r.id), r.opts.iter().map(ss).collect()),
            colors: cached(&self.lists.c, &format!("row:{}:colors", r.id), r.colors),
            id: ss(&r.id),
            kind: r.kind,
            label: ss(&r.label),
            sub: ss(&r.sub),
            on: r.on,
            value: r.value,
            min: r.min,
            max: r.max,
            step: r.step,
            unit: ss(&r.unit),
            decimals: r.decimals,
            sel: r.sel,
            mono: r.mono,
            primary: r.primary,
            text: ss(&r.text),
            enabled: r.enabled,
        }
    }

    // ---------- pages ----------

    fn page_device(&self, st: &mut UiState, d: &DevState, p: &mut Page) {
        let pal = self.pal();
        p.crumb = ("Devices".into(), d.name.clone());
        let mut status = d.status.clone();
        if !d.online && status.is_empty() {
            status = "Offline".into();
        }
        p.head = Some(Head {
            name: d.name.clone(),
            meta: d.meta.clone(),
            bat: d.battery.filter(|_| d.online).map(|b| b.pct as i32).unwrap_or(-1),
            charging: d.battery.is_some_and(|b| b.charging),
            status,
        });
        let tabs = tabs_for(d);
        let ti = st.tabs.get(&d.key).copied().unwrap_or(0).min(tabs.len() - 1);
        p.tabs = strs(&tabs);
        p.tab = ti as i32;
        match tabs[ti] {
            "Sensitivity" => self.tab_sensitivity(d, p),
            "Buttons" => self.tab_buttons(d, p),
            "Sound" => self.tab_sound(d, p),
            "Microphone" => self.tab_microphone(d, p),
            "Actuation" => self.tab_actuation(st, d, p, &pal),
            "Key test" => self.tab_key_test(d, p, &pal),
            "Test" => self.tab_pad_test(d, p, &pal),
            "Keymap" => self.tab_keymap(st, d, p, &pal),
            "Lighting" => self.tab_lighting(st, d, p),
            _ => self.tab_device(st, d, p),
        }
    }

    fn tab_sensitivity(&self, d: &DevState, p: &mut Page) {
        let Some(m) = &d.mouse else { return };
        let lo = m.min.max(50) as f32;
        let hi = (m.max as f32).max(lo + 1.0);
        let cur = m.stages.get(m.stage).copied().unwrap_or(800) as f32;
        let step = m.step.max(1) as f32;
        let frac = |v: f32| ((v.max(lo) / lo).ln() / (hi / lo).ln()).clamp(0.0, 1.0);
        let live = m.software && d.online;
        p.hero = Some(Hero {
            label: "Sensitivity".into(),
            value: cur,
            min: lo,
            max: hi,
            step,
            log: true,
            decimals: 0,
            unit: "dpi".into(),
            note: if live { format!("Stage {} of {}", m.stage + 1, m.stages.len()) } else if !d.online { "Offline".into() } else { "Onboard profile in charge".into() },
            interactive: live,
            dots: 48,
            marks: m.stages.iter().map(|&s| frac(s as f32)).collect(),
            scale: (0..5).map(|i| fmt_num(((lo * (hi / lo).powf(i as f32 / 4.0)) / step).round() * step)).collect(),
            ..Default::default()
        });
        p.stages = m.stages.iter().map(|s| s.to_string()).collect();
        p.stage = m.stage as i32;
        p.stage_editable = live;
        let dpi_btn = m.buttons.iter().any(|b| b.1.starts_with("DPI"));
        let mut note = Vec::new();
        if live {
            note.push("Click the active stage again to type a value.");
        }
        if dpi_btn {
            note.push("The DPI button cycles through these.");
        }
        p.stage_note = note.join(" ");
        let mut rows = vec![Row::seg("dpi.count", "Stages", "How many steps the DPI button goes through.", (1..=5).map(|n| n.to_string()).collect(), m.stages.len() as i32 - 1).mono()];
        if !m.rates.is_empty() {
            let sel = m.rates.iter().position(|&r| r == m.rate).map(|i| i as i32).unwrap_or(-1);
            rows.push(Row::seg("rate", "Polling rate", "How often the mouse reports. 1000 Hz is the smoothest; lower saves battery.", m.rates.iter().map(|r| format!("{r} Hz")).collect(), sel).mono());
        }
        let sub = if m.software {
            "Stipple sets DPI, polling and buttons while it runs. When it quits, the mouse goes back to its onboard profile.".to_string()
        } else {
            format!("The mouse uses the profile saved on it{}. Settings here wait until Stipple is in control.", m.onboard.as_ref().map(|o| format!(": {o}")).unwrap_or_default())
        };
        rows.push(Row::seg("software", "In control", &sub, vec!["Stipple".into(), "Onboard memory".into()], if m.software { 0 } else { 1 }));
        p.sections.push((String::new(), rows));
    }

    fn tab_buttons(&self, d: &DevState, p: &mut Page) {
        if let Some(h) = &d.headset {
            return self.tab_headset_buttons(d, h, p);
        }
        let Some(m) = &d.mouse else { return };
        let actions: Vec<String> = strs(&drv_hidpp::BUTTON_ACTIONS);
        let mut rows = Vec::new();
        for (i, (name, action)) in m.buttons.iter().enumerate() {
            if i < 2 {
                rows.push(Row::text(name, "", "Click"));
            } else {
                let sel = drv_hidpp::BUTTON_ACTIONS.iter().position(|a| a == action).map(|x| x as i32).unwrap_or(0);
                rows.push(Row::select(&format!("button.{}", i + 1), name, "", actions.clone(), sel).enabled(m.software));
            }
        }
        rows.push(Row::note(
            "",
            if m.software {
                "Remapped buttons are handled by Stipple while it runs. Quit it and every button does what the onboard profile says."
            } else {
                "Switch Sensitivity › In control to Stipple to remap buttons."
            },
        ));
        p.sections.push((String::new(), rows));
    }

    fn tab_headset_buttons(&self, d: &DevState, h: &crate::devices::Headset, p: &mut Page) {
        let actions: Vec<String> = strs(&drv_hidpp::HEADSET_ACTIONS);
        let mut rows = Vec::new();
        let beeps = d.desc.as_ref().is_some_and(|x| x.beeps_on_mute);
        for (i, (name, action)) in h.keys.iter().enumerate() {
            let sel = drv_hidpp::HEADSET_ACTIONS.iter().position(|a| a == action).map(|x| x as i32).unwrap_or(0);
            let sub = if beeps && action == "Mic mute" { "Mutes the mic in Windows; the headset beeps by itself" } else { "" };
            rows.push(Row::select(&format!("key.{}", i + 1), name, sub, actions.clone(), sel).enabled(d.online));
        }
        if let Some(v) = h.voice {
            let row = if !beeps && h.keys.iter().any(|k| k.1 == "Mic mute") {
                Row::toggle("voice", "Mute tones and battery warning", "Two tones when a Mic mute button turns the mic off (high, low) or back on (low, high), like G HUB, and a spoken warning under 5 % battery. The battery level button always speaks.", v)
            } else {
                Row::toggle("voice", "Battery warning", "Says \"Battery low, please charge\" every 15 minutes under 5 %, like G HUB. The battery level button always speaks.", v)
            };
            rows.push(row.enabled(d.online));
        }
        rows.push(Row::note("", "The headset hands its buttons over together, so Stipple runs them while it runs. Quit it and they go back to what the headset does on its own."));
        p.sections.push((String::new(), rows));
    }

    /// The big Windows volume (or mic level) slider with its mute switch.
    /// Returns false when Windows has no sound device for this headset.
    fn audio_hero(&self, d: &DevState, flow: Flow, label: &str, p: &mut Page) -> bool {
        self.audio_page.set(Some(flow));
        let Some((name, vol, muted)) = self.audio_now(d, flow) else {
            self.audio_seen.set(None);
            return false;
        };
        let v = (vol * 100.0).round();
        self.audio_seen.set(Some((v, muted)));
        p.hero = Some(Hero {
            label: label.into(),
            value: v,
            min: 0.0,
            max: 100.0,
            step: 1.0,
            unit: "%".into(),
            note: name,
            interactive: true,
            dots: 41,
            scale: strs(&["0", "25", "50", "75", "100"]),
            modes: strs(&["On", "Muted"]),
            mode: muted as i32,
            warn: muted,
            ..Default::default()
        });
        true
    }

    fn tab_sound(&self, d: &DevState, p: &mut Page) {
        let Some(h) = &d.headset else { return };
        let mut rows = Vec::new();
        if !self.audio_hero(d, Flow::Render, "Volume", p) {
            rows.push(Row::note("No Windows sound device for this headset", "Volume shows up here once Windows lists it, usually as soon as the receiver is plugged in."));
        }
        rows.push(Row::button("open.spatial", "Surround", "G HUB's DTS Headphone:X and Blue VO!CE run inside Logitech's own audio driver, so they stay with G HUB. Windows Sonic for Headphones is the surround Windows has built in: pick the headset, then Spatial audio.", "Open", false));
        if !rows.is_empty() {
            p.sections.push((String::new(), rows));
        }
        if let Some(eq) = &h.eq {
            let max = eq.max.max(1) as f32;
            let (curve, fill) = eq_paths(&eq.gains, max);
            let preset = EQ_PRESETS
                .iter()
                .position(|p| p.0 == eq.preset)
                .or_else(|| EQ_PRESETS.iter().position(|(_, g)| (0..eq.gains.len()).all(|b| g[(b * 10 / eq.gains.len()).min(9)].clamp(eq.min, eq.max) == eq.gains[b])))
                .unwrap_or(EQ_PRESETS.len());
            p.eq = Some(EqP {
                bands: eq.freqs.iter().zip(&eq.gains).map(|(f, g)| EqBand { label: ss(freq_label(*f)), gain: *g as f32 }).collect(),
                max,
                curve,
                fill,
                preset: preset as i32,
                note: format!("Equalizer · ±{} dB, kept on the headset", eq.max),
            });
        }
    }

    fn tab_microphone(&self, d: &DevState, p: &mut Page) {
        let Some(h) = &d.headset else { return };
        let mut rows = Vec::new();
        if !self.audio_hero(d, Flow::Capture, "Microphone level", p) {
            rows.push(Row::note("No Windows microphone for this headset", "The level shows up here once Windows lists it."));
        }
        if let Some(s) = h.sidetone {
            rows.push(Row::range("sidetone", "Sidetone", "How much of your own voice you hear in the headset.", s as f32, 0.0, 100.0, 1.0, 0, " %").enabled(d.online));
        }
        p.sections.push((String::new(), rows));
    }

    fn tab_lighting(&self, st: &UiState, d: &DevState, p: &mut Page) {
        if let Some(kb) = &d.keyboard {
            let Some(rgb) = &kb.rgb else { return };
            let on = rgb.effect != 0;
            p.hero = Some(Hero {
                label: "Brightness".into(),
                value: (rgb.bright as f32 * 100.0 / 255.0).round(),
                min: 0.0,
                max: 100.0,
                step: 1.0,
                unit: "%".into(),
                interactive: d.online,
                dots: 41,
                scale: strs(&["0", "25", "50", "75", "100"]),
                note: if on { String::new() } else { "Lighting is off".into() },
                ..Default::default()
            });
            let c = qmk_color(rgb.hue, rgb.sat);
            p.dots = light_dots(match rgb.effect {
                0 => Fx::Off,
                1 => Fx::Static(c),
                2 => Fx::Breathe(c),
                _ => Fx::Cycle,
            }, rgb.bright as f32 / 255.0);
            let names: Vec<String> = if kb.effects.is_empty() { (0..24).map(|i| format!("Effect {i}")).collect() } else { kb.effects.clone() };
            let sel = KB_COLORS.iter().position(|&(h, s)| (s == 0 && rgb.sat < 40) || (s != 0 && rgb.sat >= 40 && (h as i16 - rgb.hue as i16).abs() < 6)).map(|i| i as i32).unwrap_or(-1);
            p.sections.push((
                String::new(),
                vec![
                    Row::select("rgb.effect", "Effect", "", names, rgb.effect as i32),
                    Row::range("rgb.speed", "Speed", "For animated effects.", (rgb.speed as f32 * 100.0 / 255.0).round(), 0.0, 100.0, 1.0, 0, " %"),
                    Row::swatches("rgb.color", "Color", "", KB_COLORS.iter().map(|&(h, s)| qmk_color(h, s)).collect(), sel),
                    Row::note("", "Saved on the keyboard itself."),
                ],
            ));
            return;
        }
        let Some(l) = &d.light else { return };
        let Some(first) = l.per.first() else { return };
        // which zone the controls edit: 0 every zone, n zone n
        let zsel = st.light_zone.get(&d.key).copied().unwrap_or(0).min(l.per.len());
        let z = if zsel == 0 { first } else { &l.per[zsel - 1] };
        let effects = if zsel == 0 { &l.effects } else { &z.effects };
        // with every zone chosen, the controls show what the zones share
        let same = l.per.iter().all(|x| x.effect == first.effect && x.color == first.color && x.bright == first.bright);
        let shown = zsel != 0 || same;
        let off = z.effect.is_empty() || z.effect == "Off";
        p.hero = Some(Hero {
            label: "Brightness".into(),
            value: z.bright as f32,
            min: 0.0,
            max: 100.0,
            step: 1.0,
            unit: "%".into(),
            interactive: d.online,
            dots: 41,
            scale: strs(&["0", "25", "50", "75", "100"]),
            note: if !shown {
                "The zones differ; a change here sets all of them".into()
            } else if z.effect.is_empty() {
                "Showing the device's own effect".into()
            } else {
                String::new()
            },
            ..Default::default()
        });
        let c = rgb(u32::from_be_bytes([0, z.color[0], z.color[1], z.color[2]]));
        p.dots = light_dots(
            match z.effect.as_str() {
                "Static" => Fx::Static(c),
                "Breathe" => Fx::Breathe(c),
                "Cycle" => Fx::Cycle,
                _ => Fx::Off,
            },
            if off { 0.0 } else { z.bright as f32 / 100.0 },
        );
        let sel = effects.iter().position(|e| shown && *e == z.effect).map(|i| i as i32).unwrap_or(-1);
        let csel = LOGI_COLORS.iter().position(|&x| shown && x == u32::from_be_bytes([0, z.color[0], z.color[1], z.color[2]])).map(|i| i as i32).unwrap_or(-1);
        let mut rows = Vec::new();
        if l.per.len() > 1 {
            let mut names = vec!["All zones".to_string()];
            names.extend(l.zones.iter().cloned());
            rows.push(Row::seg("light.zone", "Zone", "Light every zone the same, or each one on its own.", names, zsel as i32));
        }
        rows.push(Row::seg("light.effect", "Effect", "", effects.clone(), sel));
        rows.push(Row::swatches("light.color", "Color", "", LOGI_COLORS.iter().map(|&c| rgb(c)).collect(), csel));
        let each: Vec<String> = l
            .zones
            .iter()
            .zip(&l.per)
            .map(|(n, x)| {
                let what = match x.effect.as_str() {
                    "" => "the device's own".to_string(),
                    "Static" | "Breathe" => format!("{} {}, {} %", x.effect, color_name(x.color), x.bright),
                    "Cycle" => format!("Cycle, {} %", x.bright),
                    e => e.to_string(),
                };
                format!("{n}: {what}")
            })
            .collect();
        rows.push(Row::note("", &format!("{}. Stipple sets lighting while it runs; the device's own effect returns when it quits.", each.join(" · "))));
        p.sections.push((String::new(), rows));
    }

    /// The zones the Lighting tab's controls change now (indices from 0).
    fn light_targets(&self, d: &DevState) -> Vec<usize> {
        let n = d.light.as_ref().map(|l| l.per.len()).unwrap_or(0);
        match self.st.borrow().light_zone.get(&d.key).copied().unwrap_or(0) {
            0 => (0..n).collect(),
            z if z <= n => vec![z - 1],
            _ => (0..n).collect(),
        }
    }

    /// Sets one lighting property (effect, color, bright) on the zones the
    /// Lighting tab edits.
    fn light_set(&self, d: &DevState, prop: &str, v: Value) {
        for z in self.light_targets(d) {
            self.set_dev(d, &format!("light.{}.{prop}", z + 1), v.clone());
        }
    }

    fn tab_actuation(&self, st: &mut UiState, d: &DevState, p: &mut Page, pal: &Pal) {
        let Some(kb) = &d.keyboard else { return };
        let Some(prof) = &kb.analog else { return };
        let ku = st.kb.entry(d.key.clone()).or_default();
        ku.sel.retain(|&i| i < kb.layout.len());
        let base = kb.default_layer;
        let acts: Vec<u8> = kb.layout.iter().map(|k| prof.key(k.row as usize, k.col as usize).act).collect();
        let typical = mode_of(acts.iter().copied()).unwrap_or(prof.global.act);
        let value = if ku.per_key { ku.sel.first().map(|&i| acts[i]).unwrap_or(typical) } else { typical };
        p.hero = Some(Hero {
            label: "Actuation point".into(),
            value: value as f32 / 10.0,
            min: 0.1,
            max: 3.9,
            step: 0.1,
            decimals: 1,
            unit: "mm".into(),
            note: if !ku.per_key {
                "Every key".into()
            } else if ku.sel.is_empty() {
                "Pick keys on the board".into()
            } else {
                format!("{} key{} selected", ku.sel.len(), if ku.sel.len() == 1 { "" } else { "s" })
            },
            interactive: d.online && (!ku.per_key || !ku.sel.is_empty()),
            dots: 39,
            scale: strs(&["0.1 mm", "2.0 mm", "3.9 mm"]),
            modes: strs(&["All keys", "Per key"]),
            mode: ku.per_key as i32,
            ..Default::default()
        });
        let keys = kb
            .layout
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let (bg, fg) = heat(pal, acts[i]);
                KeyData {
                    x: k.x,
                    y: k.y,
                    w: k.w,
                    h: k.h,
                    top: ss(klabel(kb, base, kb.kc(base, k.row, k.col))),
                    sub: ss(format!("{:.1}", acts[i] as f32 / 10.0)),
                    bg,
                    fg,
                    sel: ku.per_key && ku.sel.contains(&i),
                }
            })
            .collect();
        p.kb = Some(kb_p(kb, keys, true, "Lighter keys trigger sooner. The keyboard stores these itself."));
        let rt = rt_on(d, prof);
        let rt_keys: Vec<_> = kb.layout.iter().map(|k| prof.key(k.row as usize, k.col as usize)).filter(|c| c.mode == 2).collect();
        let sens = mode_of(rt_keys.iter().map(|c| c.sens)).unwrap_or(prof.global.sens).max(1);
        let rls = mode_of(rt_keys.iter().map(|c| c.rls)).unwrap_or(prof.global.rls).max(1);
        let socd = prof.socd.first().map(|s| s.kind).unwrap_or(0);
        let socd_sel = SOCD.iter().position(|x| x.0 == socd).map(|i| i as i32).unwrap_or(0);
        p.sections.push((
            "Rapid trigger".into(),
            vec![
                Row::toggle("rt", "Rapid trigger", "Keys reset the moment they start rising and fire again the moment they go down.", rt),
                Row::range("rt.press", "Press sensitivity", "", sens as f32 / 10.0, 0.1, 4.0, 0.1, 1, " mm").enabled(rt),
                Row::range("rt.release", "Release sensitivity", "", rls as f32 / 10.0, 0.1, 4.0, 0.1, 1, " mm").enabled(rt),
            ],
        ));
        p.sections.push((
            "Snap tap".into(),
            vec![Row::seg("socd", "A / D and W / S", "What happens when both keys of a pair are held.", SOCD.iter().map(|s| s.1.to_string()).collect(), socd_sel)],
        ));
        if kb.slots > 1 {
            p.sections.push((
                "Onboard profile".into(),
                vec![Row::seg("slot", "Slot", "The keyboard keeps these itself. A Stipple profile remembers which one to use.", (1..=kb.slots).map(|n| n.to_string()).collect(), kb.slot as i32).mono()],
            ));
        }
    }

    /// Live key travel, read from the keyboard while this page is open.
    fn tab_key_test(&self, d: &DevState, p: &mut Page, pal: &Pal) {
        let Some(kb) = &d.keyboard else { return };
        let Some(prof) = &kb.analog else { return };
        if d.online {
            *self.test_page.borrow_mut() = Some(d.key.clone());
        }
        let base = kb.default_layer;
        let mm = |t: u8| t as f32 / 60.0;
        let get = |v: &Vec<u8>, i: usize| v.get(i).copied().unwrap_or(0);
        let last = kb.last.filter(|&i| i < kb.layout.len());
        let name = |i: usize| {
            let k = &kb.layout[i];
            klabel(kb, base, kb.kc(base, k.row, k.col))
        };
        let (value, note, marks) = match last {
            Some(i) => {
                let k = &kb.layout[i];
                let act = prof.key(k.row as usize, k.col as usize).act;
                let down = kb.down.get(i).copied().unwrap_or(false);
                (
                    mm(get(&kb.travel, i)),
                    format!("{}  ·  deepest {:.2} mm  ·  fires at {:.1} mm{}", name(i), mm(get(&kb.peak, i)), act as f32 / 10.0, if down { "  ·  pressed" } else { "" }),
                    vec![act as f32 / 10.0],
                )
            }
            None => (0.0, if d.online { "Press any key".into() } else { "Offline".into() }, vec![]),
        };
        p.hero = Some(Hero {
            label: "Key travel".into(),
            value,
            min: 0.0,
            max: 4.0,
            step: 0.01,
            decimals: 2,
            unit: "mm".into(),
            note,
            interactive: false,
            dots: 40,
            marks,
            scale: strs(&["0 mm", "2.0 mm", "4.0 mm"]),
            ..Default::default()
        });
        let keys = kb
            .layout
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let t = get(&kb.travel, i);
                let down = kb.down.get(i).copied().unwrap_or(false);
                // deeper keys fill with the accent color
                let f = (mm(t) / 4.0).clamp(0.0, 1.0);
                let bg = if t == 0 { pal.key } else { mix(pal.key, pal.accent, 0.25 + 0.75 * f) };
                let fg = if f > 0.5 { pal.accent_fg } else { pal.text };
                let peak = get(&kb.peak, i);
                KeyData {
                    x: k.x,
                    y: k.y,
                    w: k.w,
                    h: k.h,
                    top: ss(klabel(kb, base, kb.kc(base, k.row, k.col))),
                    sub: ss(if t > 0 { format!("{:.1}", mm(t)) } else if peak > 0 { format!("{:.1}", mm(peak)) } else { String::new() }),
                    bg,
                    fg: if t == 0 && peak > 0 { pal.muted } else { fg },
                    sel: down,
                }
            })
            .collect();
        p.kb = Some(kb_p(kb, keys, false, "Each key shows how far it is pressed, in mm. Outlined keys count as pressed. Grey numbers are the deepest press so far."));
        p.sections.push((
            String::new(),
            vec![
                Row::button("test.reset", "Deepest presses", "Clear the grey numbers and start over.", "Reset", false).enabled(d.online),
                Row::note("", "Stipple reads the keys only while this page is open. The keyboard reports travel in 1/60 mm steps (4.0 mm full travel)."),
            ],
        ));
    }

    /// A controller's live input test: buttons light up while held, triggers
    /// and sticks show how far they are pushed.
    fn tab_pad_test(&self, d: &DevState, p: &mut Page, pal: &Pal) {
        let Some(pad) = &d.pad else { return };
        if d.online {
            *self.test_page.borrow_mut() = Some(d.key.clone());
        }
        // where each place sits on the drawing, in key units
        let at = |place: &str| -> (f32, f32, f32, f32) {
            match place {
                "lt" => (0.5, 0.0, 2.5, 0.9),
                "lb" => (0.5, 1.0, 2.5, 0.9),
                "rt" => (12.0, 0.0, 2.5, 0.9),
                "rb" => (12.0, 1.0, 2.5, 0.9),
                "pad" => (5.25, 1.0, 4.5, 1.6),
                "back" => (4.0, 2.2, 1.2, 1.0),
                "start" => (9.8, 2.2, 1.2, 1.0),
                "home" => (6.9, 2.8, 1.2, 1.0),
                "mute" => (6.9, 3.9, 1.2, 0.8),
                "up" => (2.0, 2.4, 1.0, 1.0),
                "left" => (1.0, 3.4, 1.0, 1.0),
                "right" => (3.0, 3.4, 1.0, 1.0),
                "down" => (2.0, 4.4, 1.0, 1.0),
                "north" => (12.0, 2.4, 1.0, 1.0),
                "west" => (11.0, 3.4, 1.0, 1.0),
                "east" => (13.0, 3.4, 1.0, 1.0),
                "south" => (12.0, 4.4, 1.0, 1.0),
                "ls" => (4.4, 4.6, 1.6, 1.6),
                "rs" => (9.0, 4.6, 1.6, 1.6),
                _ => (0.0, 6.5, 1.0, 1.0),
            }
        };
        let fill = |f: f32| if f <= 0.02 { pal.key } else { mix(pal.key, pal.accent, 0.25 + 0.75 * f.clamp(0.0, 1.0)) };
        let ink = |f: f32| if f > 0.5 { pal.accent_fg } else { pal.text };
        let signed = |v: f32| format!("{}{:.2}", if v < 0.0 { "−" } else { "+" }, v.abs());
        let keys = pad
            .buttons
            .iter()
            .map(|&(place, label, held)| {
                let (x, y, w, h) = at(place);
                // triggers and sticks show their travel; buttons are on or off
                let (f, sub) = match place {
                    "lt" | "rt" => {
                        let t = pad.triggers[(place == "rt") as usize];
                        (t, format!("{:.0} %", t * 100.0))
                    }
                    "ls" | "rs" => {
                        let (sx, sy) = pad.sticks[(place == "rs") as usize];
                        let m = (sx * sx + sy * sy).sqrt();
                        (if held { 1.0 } else { m }, format!("{} {}", signed(sx), signed(sy)))
                    }
                    _ => (if held { 1.0 } else { 0.0 }, String::new()),
                };
                KeyData { x, y, w, h, top: ss(label), sub: ss(sub), bg: fill(f), fg: ink(f), sel: held }
            })
            .collect::<Vec<_>>();
        let w = keys.iter().map(|k| k.x + k.w).fold(1.0f32, f32::max);
        let h = keys.iter().map(|k| k.y + k.h).fold(1.0f32, f32::max);
        let note = if !d.online {
            "Offline".to_string()
        } else if pad.live {
            "Press buttons and move the sticks. Sticks show left/right and up/down from −1 to +1.".to_string()
        } else {
            "Starting…".to_string()
        };
        p.kb = Some(KbP { w, h, legend: false, note, keys });
        let mut rows = Vec::new();
        if pad.rumble {
            rows.push(Row::button("pad.rumble", "Rumble", "Both motors, for a moment.", "Test", false).enabled(d.online));
        }
        rows.push(Row::note("", "Stipple reads the controller only while this page is open, and its battery once a minute."));
        p.sections.push((String::new(), rows));
    }

    fn tab_keymap(&self, st: &mut UiState, d: &DevState, p: &mut Page, pal: &Pal) {
        let Some(kb) = &d.keyboard else { return };
        let ku = st.kb.entry(d.key.clone()).or_default();
        let layer = ku.layer.unwrap_or(kb.default_layer).min(kb.layers.saturating_sub(1));
        if ku.km_key.is_some_and(|i| i >= kb.layout.len()) {
            ku.km_key = None;
        }
        let keys = kb
            .layout
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let kc = kb.kc(layer, k.row, k.col);
                let pass = kc == keycodes::TRANSPARENT;
                KeyData {
                    x: k.x,
                    y: k.y,
                    w: k.w,
                    h: k.h,
                    top: ss(if pass { String::new() } else { klabel(kb, layer, kc) }),
                    sub: ss(if pass { "▽" } else { "" }),
                    bg: if ku.km_key == Some(i) { pal.surface2 } else { pal.key },
                    fg: if pass { pal.muted } else { pal.text },
                    sel: ku.km_key == Some(i),
                }
            })
            .collect();
        p.kb = Some(kb_p(kb, keys, false, "Changes are written to the keyboard right away. ▽ passes the key through to the layer below."));
        let g = groups();
        let gi = ku.group.min(g.len() - 1);
        let sel = ku.km_key.and_then(|i| kb.layout.get(i));
        let cur = sel.map(|k| kb.kc(layer, k.row, k.col));
        p.km = Some(KmP {
            layers: kb.layer_names.clone(),
            layer: layer as i32,
            from: sel.map(|k| klabel(kb, kb.default_layer, kb.kc(kb.default_layer, k.row, k.col))).unwrap_or_else(|| "—".into()),
            to: cur.map(|c| klabel(kb, layer, c)).unwrap_or_else(|| "—".into()),
            groups: g.iter().map(|x| x.0.to_string()).collect(),
            group: gi as i32,
            items: g[gi].1.iter().map(|x| x.1.clone()).collect(),
            item: cur.and_then(|c| g[gi].1.iter().position(|x| x.0 == c)).map(|i| i as i32).unwrap_or(-1),
        });
    }

    /// One line on Logitech's firmware package for this device, from the
    /// read-only dry run (cached per device and firmware version).
    fn dfu_plan(&self, d: &DevState, i: &crate::hidpp::FwInfo) -> Rc<crate::dfu::Plan> {
        let k = format!("{}|{}|{:04X}|{:?}", d.key, d.firmware, d.pid, i.dfu);
        if let Some(p) = self.dfu_checked.borrow().get(&k) {
            return p.clone();
        }
        let t = crate::dfu::Target { name: &d.name, vid: d.vid, pid: d.pid, firmware: &d.firmware, info: i };
        let p = Rc::new(crate::dfu::plan(&t));
        self.dfu_checked.borrow_mut().insert(k, p.clone());
        p
    }

    /// The Update button on a Logitech device's page: the first click asks to
    /// confirm, the second writes Logitech's package to the device. Stipple
    /// lets go of the maker's devices meanwhile and picks them up again after.
    fn dfu_flash(&self) {
        let Some(d) = self.cur_dev() else { return };
        let Some(i) = d.fwinfo.clone() else { return };
        if self.st.borrow().fw_job.is_some() {
            self.toast("A firmware update is already running.");
            return;
        }
        let plan = self.dfu_plan(&d, &i);
        let Some(p) = plan.package.clone().filter(|_| plan.ready) else { return };
        let asked = self.st.borrow_mut().dfu_confirm.replace(d.key.clone());
        if asked.as_ref() != Some(&d.key) {
            self.refresh();
            return;
        }
        self.st.borrow_mut().dfu_confirm = None;
        let (vid, pid, name) = (d.vid, d.pid, d.name.clone());
        self.st.borrow_mut().fw_job = Some((format!("{vid:04X}:{pid:04X}"), "Starting…".into()));
        self.refresh();
        let (reg, mgr) = (self.reg.clone(), self.mgr.clone());
        *self.dfu_thread.borrow_mut() = std::thread::Builder::new()
            .name("dfu".into())
            .spawn(move || {
                let say = |s: String| {
                    let _ = slint::invoke_from_event_loop(move || {
                        with_app(|a| {
                            a.toast(s.clone());
                            a.fw_status(s);
                        })
                    });
                };
                crate::trace!("dfu: updating {name} ({vid:04X}:{pid:04X}) to {}", p.version);
                reg.paused.lock().unwrap().push(vid);
                let _ = mgr.send(Msg::Rescan);
                say("Stipple lets go of the device for the update. Keep the cable plugged in.".into());
                // the device threads close it before the update opens it
                std::thread::sleep(Duration::from_millis(1800));
                let r = crate::dfu::flash(vid, pid, &p, &|s, _| say(s.to_string()));
                crate::trace!("dfu: {r:?}");
                reg.paused.lock().unwrap().retain(|v| *v != vid);
                let _ = mgr.send(Msg::Rescan);
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(|a| {
                        a.st.borrow_mut().fw_job = None;
                        a.dfu_checked.borrow_mut().clear();
                        match r {
                            Ok(v) => {
                                a.toast(format!("{name} runs firmware {v} now."));
                                Timer::single_shot(Duration::from_secs(10), || with_app(|a| a.check_updates(false)));
                            }
                            Err(e) => a.toast(format!("{name}: {e}")),
                        }
                        a.refresh();
                    })
                });
            })
            .ok();
    }

    /// Downloads the Logitech firmware package the update list pins for a
    /// device (index `i` in `Found::firmware`), so it can be checked without
    /// G HUB. Nothing is sent to the device.
    fn fetch_package(&self, i: usize) {
        let Some(x) = self.st.borrow().found.as_ref().and_then(|f| f.firmware.get(i).cloned()) else { return };
        let Some(p) = x.fw.package.clone() else { return };
        if self.dfu_fetching.replace(true) {
            return;
        }
        self.refresh();
        std::thread::Builder::new()
            .name("package".into())
            .spawn(move || {
                let r = updates::fetch_package(&p, &|_| {});
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(|a| {
                        a.dfu_fetching.set(false);
                        a.dfu_checked.borrow_mut().clear();
                        match r {
                            Ok(path) => {
                                crate::trace!("firmware package: {}", path.display());
                                a.toast(format!("{}: Logitech's firmware package is downloaded and checked.", x.name));
                            }
                            Err(e) => a.toast(format!("{}: {e}", x.name)),
                        }
                        a.refresh();
                    })
                });
            })
            .ok();
    }

    fn tab_device(&self, st: &UiState, d: &DevState, p: &mut Page) {
        let mut rows = vec![
            Row::text("Name", "", &d.name),
            Row::text("Connection", if d.online { "" } else if d.limited { "Connected; settings need the USB-C cable" } else { "Offline right now" }, &d.link),
            Row::text("ID", "", &format!("{:04X}:{:04X}", d.vid, d.pid)),
            Row::text("Protocol", "", &d.protocol),
            Row::text("Firmware", "", if d.firmware.is_empty() { "—" } else { &d.firmware }),
        ];
        let info = d.fwinfo.as_ref().filter(|i| i.dfu != crate::hidpp::Dfu::None);
        if let Some(i) = info {
            if !i.bootloader.is_empty() {
                rows.push(Row::text("Bootloader", "Stays in place when the firmware is updated, so an interrupted update can be repeated.", &i.bootloader));
            }
            let mode = match i.dfu {
                crate::hidpp::Dfu::Control { feature, ready } => format!("{} · {}", crate::hidpp::feature_name(feature), if ready { "available" } else { "not available now" }),
                crate::hidpp::Dfu::Bootloader => "In update mode now".into(),
                crate::hidpp::Dfu::Rdfu => "RDFU".into(),
                crate::hidpp::Dfu::None => String::new(),
            };
            rows.push(Row::text("Update mode", "How the device takes new firmware over HID++.", &mode));
        }
        if let Some(b) = d.battery {
            let t = if b.mv > 0 { format!("{} % · {} mV", b.pct, b.mv) } else { format!("{} %", b.pct) };
            rows.push(Row::text("Battery", &d.battery_src, &t));
        }
        let drv = match &d.desc {
            Some(x) => format!("{} v{}{}", x.id, x.version, if x.installed { "" } else { " (built in)" }),
            None => "Generic".into(),
        };
        rows.push(Row::text("Driver", "The device file that tells Stipple what this device can do.", &drv));
        p.sections.push(("About this device".into(), rows));

        if !d.timers.is_empty() {
            let rows = d
                .timers
                .iter()
                .map(|t| {
                    let opts = t.options();
                    let sel = opts.iter().position(|&s| s == t.secs).map_or(-1, |i| i as i32);
                    Row::select(&format!("sleep.{}", t.id), &t.label, &t.sub, opts.into_iter().map(crate::devices::duration_text).collect(), sel).enabled(d.online)
                })
                .collect();
            p.sections.push(("Power saving".into(), rows));
        }

        let mut up = Vec::new();
        if let Some(f) = &st.found {
            if let Some(i) = d.desc.as_ref().and_then(|x| f.drivers.iter().position(|(dr, _, _)| dr.id == x.id)) {
                let (dr, _, cur) = &f.drivers[i];
                up.push(Row::button(&format!("upd.drv.{i}"), &format!("Driver v{}", dr.version), &format!("Installed: v{cur}. {}", dr.notes), "Install", true));
            }
        }
        let vp = format!("{:04X}:{:04X}", d.vid, d.pid);
        let fw = st.found.as_ref().and_then(|f| f.firmware.iter().position(|x| x.dev == vp).map(|i| (i, &f.firmware[i])));
        if let Some((i, x)) = fw {
            up.push(fw_row(i, x, st.fw_job.as_ref(), None));
        } else if d.desc.as_ref().is_some_and(|x| x.firmware.is_some()) {
            up.push(Row::button("fw.open", "Firmware downloads", "Firmware is flashed with the maker's own tool. Stipple lets you know when a new version is listed.", "Open", false));
        }
        if let Some(i) = info {
            let plan = self.dfu_plan(d, i);
            let have = plan.version.as_deref();
            // the update list pins Logitech's package, and this PC has neither
            // that file nor a package as new
            let get = fw.filter(|(_, x)| {
                let Some(path) = x.fw.package.as_ref().and_then(updates::package_path) else { return false };
                let as_new = have.is_some_and(|h| !x.fw.version.is_empty() && !updates::newer(&x.fw.version, h));
                !path.exists() && !as_new
            });
            if let Some((fi, x)) = get {
                let size = x.fw.package.as_ref().map(|p| p.size).unwrap_or(0);
                let kb = if size > 0 { format!(" ({} KB)", size.div_ceil(1024)) } else { String::new() };
                let busy = self.dfu_fetching.get();
                let v = if x.fw.version.is_empty() { String::new() } else { format!(" {}", x.fw.version) };
                up.push(
                    Row::button(
                        &format!("dfu.get.{fi}"),
                        "Logitech's firmware package",
                        &format!("Stipple can download the{v} package from Logitech's update server{kb}, check its checksum and check it against the device. Nothing is sent to the device."),
                        if busy { "Downloading…" } else { "Download" },
                        false,
                    )
                    .enabled(!busy),
                );
            }
            let job = st.fw_job.as_ref().filter(|j| j.0 == vp);
            if let Some((_, status)) = job {
                up.push(Row::button("dfu.flash", "Firmware update", status, "Updating…", false).enabled(false));
            } else if plan.ready {
                let v = plan.version.clone().unwrap_or_default();
                let title = if i.dfu == crate::hidpp::Dfu::Bootloader { "Finish the firmware update".to_string() } else { format!("Firmware {v} from Logitech") };
                let (sub, button) = if st.dfu_confirm.as_ref() == Some(&d.key) {
                    (
                        "Keep the USB cable plugged in until Stipple says it's done (about a minute). If the update is interrupted, the device waits in update mode and the update can be run again."
                            .to_string(),
                        "Confirm",
                    )
                } else {
                    (plan.summary.clone(), "Update")
                };
                up.push(Row::button("dfu.flash", &title, &sub, button, true));
            } else if have.is_some() || get.is_none() {
                up.push(Row::note("Logitech's firmware package", &format!("{} stipple --dfu lists every step of the update.", plan.summary)));
            }
        }
        if !up.is_empty() {
            p.sections.push(("Updates".into(), up));
        }
    }

    fn page_other(&self, st: &UiState, p: &mut Page) {
        p.crumb = ("Stipple".into(), "Other devices".into());
        p.title = Some((
            "Other devices".into(),
            "Everything else that's plugged in. These work as normal; Stipple has no driver for their extra settings yet. Adding one is a small device file or driver.".into(),
            vec![],
        ));
        let plain = self.reg.plain.lock().unwrap().clone();
        let mut rows: Vec<Row> = Vec::new();
        let mut fw = Vec::new();
        for x in &plain {
            let vp = format!("{:04X}:{:04X}", x.vid, x.pid);
            let rev = updates::usb_rev(x.release);
            let what = if rev.is_empty() { x.what.clone() } else { format!("{} · USB revision {rev}", x.what) };
            rows.push(Row::text(&x.name, &what, &vp));
            if let Some((i, f)) = st.found.as_ref().and_then(|f| f.firmware.iter().position(|y| y.dev == vp).map(|i| (i, &f.firmware[i]))) {
                fw.push(fw_row(i, f, st.fw_job.as_ref(), Some(&x.name)));
            }
        }
        if rows.is_empty() {
            rows.push(Row::note("Nothing else found", ""));
        }
        p.sections.push((String::new(), rows));
        if !fw.is_empty() {
            p.sections.push(("Firmware".into(), fw));
        }
        let sub = if st.report.is_empty() {
            "Saves what every connected device says about itself to a text file, serial numbers left out. Nothing is sent: attach the file to an issue on GitHub to ask for a device.".to_string()
        } else {
            st.report.clone()
        };
        p.sections.push((
            "Help add a device".into(),
            vec![Row::button("report.save", "Device report", &sub, if st.reporting { "Saving…" } else { "Save" }, false).enabled(!st.reporting)],
        ));
    }

    fn page_profiles(&self, st: &mut UiState, devs: &[DevState], p: &mut Page) {
        p.crumb = ("Stipple".into(), "Profiles".into());
        p.title = Some((
            "Profiles".into(),
            "A profile holds device and Windows settings. Link apps to a profile and it switches on when they come to the front.".into(),
            vec!["New profile".into()],
        ));
        let c = self.cfg.lock().unwrap();
        if st.editing >= c.profiles.len() as i32 {
            st.editing = -1;
        }
        let name_of = |k: &str| devs.iter().find(|d| d.key == k).map(|d| d.name.clone()).unwrap_or_else(|| k.to_string());
        p.profiles = c
            .profiles
            .iter()
            .enumerate()
            .map(|(i, pr)| {
                let mut parts: Vec<String> = pr.devices.iter().filter(|(_, s)| !s.is_empty()).map(|(k, _)| name_of(k)).collect();
                if !pr.windows.is_empty() {
                    parts.push("Windows".into());
                }
                let summary = if i == 0 {
                    if parts.is_empty() { "The base every other profile starts from.".to_string() } else { format!("The base for every profile · {}", parts.join(", ")) }
                } else if parts.is_empty() {
                    "Same as Default. Change something while it's active to save it here.".to_string()
                } else {
                    parts.join(", ")
                };
                ProfileData {
                    name: ss(&pr.name),
                    apps: ss(if pr.apps.is_empty() { "No linked apps".to_string() } else { pr.apps.join("  ·  ") }),
                    summary: ss(summary),
                    hotkey: ss(if i < 9 { format!("Ctrl Alt Shift {}", i + 1) } else { String::new() }),
                    active: pr.name == c.app.active_profile,
                }
            })
            .collect();
        p.sections.push((
            "Switching".into(),
            vec![
                Row::toggle("auto_switch", "Switch with the app in front", "Goes back to the profile you picked when you leave the app.", c.app.auto_switch),
                Row::toggle("switch_toast", "Notify on automatic switches", "", c.app.switch_toast),
                Row::note("", "Ctrl + Alt + Shift + 1…9 switches profiles from anywhere."),
            ],
        ));
    }

    fn page_windows(&self, p: &mut Page) {
        p.crumb = ("Stipple".into(), "Windows".into());
        let active = self.cfg.lock().unwrap().app.active_profile.clone();
        p.title = Some((
            "Windows".into(),
            format!("Pointer and keyboard settings Windows applies to every device. Changes are saved in the {active} profile."),
            vec!["Windows settings".into()],
        ));
        let i = winsys::read_input();
        p.sections.push((
            "Mouse".into(),
            vec![
                Row::range("win.pointer", "Pointer speed", "Windows' own multiplier. 10 leaves your DPI untouched.", i.pointer as f32, 1.0, 20.0, 1.0, 0, ""),
                Row::toggle("win.epp", "Enhance pointer precision", "Windows' pointer acceleration. Most players turn it off.", i.epp),
                Row::range("win.wheel", "Scroll lines", "Lines per wheel notch.", i.wheel as f32, 1.0, 20.0, 1.0, 0, ""),
                Row::range("win.dbl", "Double-click time", "", i.dbl as f32, 200.0, 900.0, 10.0, 0, " ms"),
                Row::toggle("win.swap", "Swap primary button", "For left-handed use.", i.swap),
            ],
        ));
        p.sections.push((
            "Keyboard".into(),
            vec![
                Row::seg("win.rep_delay", "Repeat delay", "How long a key is held before it repeats.", strs(&["250 ms", "500 ms", "750 ms", "1 s"]), i.rep_delay as i32).mono(),
                Row::range("win.rep_rate", "Repeat rate", "", i.rep_rate as f32, 0.0, 31.0, 1.0, 0, ""),
            ],
        ));
    }

    fn page_settings(&self, st: &UiState, p: &mut Page) {
        p.crumb = ("Stipple".into(), "Settings".into());
        p.title = Some(("Settings".into(), "Stipple lives in the notification area. With its window closed it frees the window entirely.".into(), vec![]));
        let c = self.cfg.lock().unwrap();
        let a = &c.app;
        let pal = palette(a.theme == "light" || (a.theme == "system" && winsys::apps_light()), &a.accent);
        p.sections.push((
            "General".into(),
            vec![
                Row::toggle("autostart", "Start with Windows", "Starts in the notification area.", a.autostart),
                Row::toggle("start_minimized", "Start without a window", "", a.start_minimized),
                Row::toggle("close_to_tray", "Keep running when closed", "Off quits Stipple and hands devices back to their onboard settings.", a.close_to_tray),
            ],
        ));
        p.sections.push((
            "Appearance".into(),
            vec![
                Row::seg("theme", "Theme", "", THEMES.iter().map(|t| t.1.to_string()).collect(), THEMES.iter().position(|t| t.0 == a.theme).unwrap_or(0) as i32),
                Row::swatches("accent", "Accent", "", ACCENTS.iter().map(|x| if x.1 == 0 { pal.text } else { rgb(if pal.light { x.2 } else { x.1 }) }).collect(), ACCENTS.iter().position(|x| x.0 == a.accent).unwrap_or(0) as i32),
                Row::seg("dots", "Dot grid", "The matrix behind everything.", DOTS.iter().map(|d| d.1.to_string()).collect(), DOTS.iter().position(|d| d.0 == a.dots).unwrap_or(0) as i32),
            ],
        ));
        p.sections.push((
            "Notifications".into(),
            vec![Row::range("low_battery", "Low battery warning", "A notification when a wireless device drops to this level.", a.low_battery as f32, 5.0, 50.0, 1.0, 0, " %")],
        ));
        p.sections.push((
            "Devices".into(),
            vec![
                Row::toggle("hidpp", "Logitech devices", "HID++ mice and headsets.", a.hidpp),
                Row::toggle("via", "VIA keyboards", "Keychron and other QMK boards.", a.via),
                Row::toggle("software_mode", "Stipple drives Logitech mice", "Off leaves them on their onboard profile.", a.software_mode),
                Row::toggle("ghub_warning", "Warn when G HUB is running", "", a.ghub_warning),
            ],
        ));
        if crate::ghub::available() {
            let sub = if st.ghub_import.is_empty() { "Copies DPI, polling rate, buttons, lighting and equalizer from G HUB's current profile into Default. G HUB is left as it is.".to_string() } else { st.ghub_import.clone() };
            p.sections.push(("G HUB".into(), vec![Row::button("ghub.import", "Import settings", &sub, "Import", false)]));
        }
        let mut up = vec![
            Row::toggle("check_updates", "Check for updates", "Once a day. Only the list of versions is downloaded; nothing is sent about you or your devices.", a.check_updates),
            Row::toggle("auto_drivers", "Install device files by themselves", "When you plug in something Stipple has no file for, it looks in the list right away and installs a match (checked against its SHA-256). Newer versions of installed files go in the same way.", a.auto_drivers).enabled(a.check_updates),
            Row::field("update_url", "Update source", "Empty uses the official list on GitHub. Turn the check off to never go online.", &a.update_url, "github.com/Yassan01/stipple"),
        ];
        let last = if st.checking {
            "Checking…".to_string()
        } else if !st.update_status.is_empty() {
            st.update_status.clone()
        } else if a.last_update_check > 0 {
            format!("Last checked {}", ago(a.last_update_check))
        } else {
            "Never checked".into()
        };
        up.push(Row::button("upd.check", "Drivers, firmware and Stipple", &last, if st.checking { "Checking…" } else { "Check now" }, false).enabled(!st.checking));
        if let Some(f) = &st.found {
            if let Some(r) = &f.app {
                up.push(Row::button("upd.app", &format!("Stipple {}", r.version), &r.notes, "Download", true));
            }
            for (i, (d, name, cur)) in f.drivers.iter().enumerate() {
                let what = if *cur == 0 { "New device support".to_string() } else { format!("v{cur} → v{}", d.version) };
                up.push(Row::button(&format!("upd.drv.{i}"), &format!("{name} driver"), &format!("{what}. {}", d.notes), "Install", true));
            }
            for (i, x) in f.firmware.iter().enumerate() {
                if x.newer || st.fw_job.as_ref().is_some_and(|j| j.0 == x.dev) {
                    up.push(fw_row(i, x, st.fw_job.as_ref(), Some(&x.name)));
                }
            }
        }
        p.sections.push(("Updates".into(), up));
        p.sections.push((
            "About".into(),
            vec![
                Row::text("Stipple", "Built with Slint.", env!("CARGO_PKG_VERSION")),
                Row::button("open.config", "Settings folder", "Profiles and settings are plain TOML files.", "Open", false),
            ],
        ));
    }
}

fn rt_on(d: &DevState, p: &crate::via::AnalogProfile) -> bool {
    let Some(kb) = &d.keyboard else { return false };
    let n = kb.layout.len().max(1);
    kb.layout.iter().filter(|k| p.key(k.row as usize, k.col as usize).mode == 2).count() * 2 > n
}

fn kb_p(kb: &devices::Keyboard, keys: Vec<KeyData>, legend: bool, note: &str) -> KbP {
    let w = kb.layout.iter().map(|k| k.x + k.w).fold(1.0f32, f32::max);
    let h = kb.layout.iter().map(|k| k.y + k.h).fold(1.0f32, f32::max);
    KbP { w, h, legend, note: note.into(), keys }
}

/// Key colors for an actuation depth in 0.1 mm: shallow keys are bright.
fn heat(p: &Pal, act: u8) -> (Color, Color) {
    let t = ((act.clamp(1, 39) as f32 - 1.0) / 38.0).clamp(0.0, 1.0);
    let bg = mix(p.text, p.key, 0.3 + 0.68 * t);
    let fg = if t < 0.25 { p.bg } else { p.text };
    (bg, fg)
}

enum Fx {
    Off,
    Static(Color),
    Breathe(Color),
    Cycle,
}

fn light_dots(fx: Fx, bright: f32) -> Vec<LightDot> {
    let n = 28;
    let b = bright.clamp(0.0, 1.0);
    (0..n)
        .map(|i| {
            let f = i as f32 / n as f32;
            match &fx {
                Fx::Off => LightDot { c: rgb(0x83837E), o: 0.25 },
                Fx::Static(c) => LightDot { c: *c, o: 0.2 + 0.8 * b },
                Fx::Breathe(c) => LightDot { c: *c, o: (0.2 + 0.8 * b) * (0.25 + 0.75 * (0.5 + 0.5 * (f * std::f32::consts::TAU * 1.5).sin())) },
                Fx::Cycle => LightDot { c: hsv(f * 360.0, 0.75, 1.0), o: 0.2 + 0.8 * b },
            }
        })
        .collect()
}

/// The view to show: the chosen one, or the first device while the chosen
/// device is missing (it comes back by itself when replugged).
fn eff_view(view: &str, devs: &[DevState]) -> String {
    if PAGES.contains(&view) || devs.iter().any(|d| d.key == view) {
        view.to_string()
    } else {
        devs.first().map(|d| d.key.clone()).unwrap_or_default()
    }
}

/// Keychron's Cmd/Opt keycodes act as Win/Alt on the Windows layers.
fn klabel(kb: &devices::Keyboard, layer: u8, kc: u16) -> String {
    let l = keycodes::label(kc);
    if kb.layer_names.get(layer as usize).is_some_and(|n| n.contains("Mac")) {
        return l;
    }
    match l.as_str() {
        "Cmd" => "Win".into(),
        "Opt" => "Alt".into(),
        _ => l,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dfu::{Image, Package, Plan, Source};
    use std::sync::mpsc::{channel, Receiver};

    /// The app without window, tray and real devices.
    fn app() -> (Rc<App>, Receiver<Msg>) {
        // quit() saves the settings: should it ever get that far here, then not over real ones
        std::env::set_var("APPDATA", std::env::temp_dir().join("stipple-test-settings"));
        let mut cfg = Config::default();
        cfg.app.check_updates = false;
        let (mgr, sent) = channel();
        (App::new(Arc::new(Mutex::new(cfg)), Registry::new(Box::new(|| {})), mgr, UiState::default()), sent)
    }

    /// Plugs in a device with a firmware package that is ready to be written.
    /// The image is empty, so `dfu::flash` refuses it before it opens a device.
    fn plug_in(a: &App, key: &str) {
        let d = DevState { key: key.into(), fwinfo: Some(Default::default()), ..Default::default() };
        let image = Image { entity: 0, magic: String::new(), blocks: vec![], packets: 1, reset_inside: None };
        let package = Package { source: Source::File("".into()), version: "2".into(), ids: vec![], usb_only: true, file: String::new(), size: 0, sha256: String::new(), image, data: vec![] };
        let plan = Plan { summary: String::new(), lines: vec![], newer: true, version: None, ready: true, reinstall: false, package: Some(package) };
        a.dfu_checked.borrow_mut().insert(format!("{key}||0000|{:?}", crate::hidpp::Dfu::None), Rc::new(plan));
        a.reg.put(d);
    }

    #[test]
    fn a_firmware_update_needs_two_clicks_on_the_same_device() {
        let (a, _sent) = app();
        plug_in(&a, "mouse");
        plug_in(&a, "headset");
        let writing = || a.st.borrow().fw_job.is_some();
        a.nav("mouse");
        a.dfu_flash();
        a.nav("headset");
        a.dfu_flash();
        assert!(!writing(), "one click on the headset must not write to it");
        a.nav("mouse");
        a.dfu_flash();
        assert!(!writing(), "the click before going away must not count any more");
        a.dfu_flash();
        assert!(writing());
    }

    #[test]
    fn quit_does_not_stop_a_firmware_update() {
        let (a, sent) = app();
        plug_in(&a, "mouse");
        a.dfu_flash();
        a.dfu_flash();
        a.quit();
        assert!(!sent.try_iter().any(|m| matches!(m, Msg::Quit(_))));
    }
}
