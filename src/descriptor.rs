//! Device descriptors ("drivers"): TOML files describing what a device can't
//! report about itself. Built-in ones are compiled in; newer versions installed
//! by the updater in %APPDATA%\Stipple\devices override them.

use serde::Deserialize;
use std::sync::{Arc, OnceLock, RwLock};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub rows: u8,
    pub cols: u8,
    pub keys: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Descriptor {
    pub id: String,
    pub version: u32,
    #[serde(rename = "match")]
    pub matches: Vec<String>,
    pub name: Option<String>,
    pub kind: Option<String>,
    pub link: Option<String>,
    pub firmware: Option<String>,
    pub buttons: Vec<String>,
    /// Headset buttons reported as G-keys, in key order, and what each does
    /// by default (an action from drv_hidpp::HEADSET_ACTIONS).
    pub keys: Vec<String>,
    pub key_actions: Vec<String>,
    /// The headset beeps by itself whenever its mic is muted or unmuted, also
    /// when Windows does it (the G733), so Stipple plays no mute tones.
    pub beeps_on_mute: bool,
    pub zones: Vec<String>,
    pub layer_names: Vec<String>,
    pub effects: Vec<String>,
    pub battery_curve: Vec<[u16; 2]>,
    pub layout: Option<Layout>,
    #[serde(skip)]
    pub installed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyPos {
    pub row: u8,
    pub col: u8,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Layout {
    pub fn parse(&self) -> Vec<KeyPos> {
        self.keys
            .split_whitespace()
            .filter_map(|t| {
                let v: Vec<f32> = t.split(',').filter_map(|n| n.parse().ok()).collect();
                if v.len() < 4 {
                    return None;
                }
                Some(KeyPos {
                    row: v[0] as u8,
                    col: v[1] as u8,
                    x: v[2],
                    y: v[3],
                    w: *v.get(4).unwrap_or(&1.0),
                    h: *v.get(5).unwrap_or(&1.0),
                })
            })
            .collect()
    }
}

const BUILTIN: &[&str] = &[
    include_str!("../devices/keychron-k10-he-iso.toml"),
    include_str!("../devices/keychron-k10-he-ansi.toml"),
    include_str!("../devices/logitech-g703.toml"),
    include_str!("../devices/logitech-g733.toml"),
    include_str!("../devices/logitech-g533.toml"),
];

static ALL: OnceLock<RwLock<Vec<Arc<Descriptor>>>> = OnceLock::new();

fn store() -> &'static RwLock<Vec<Arc<Descriptor>>> {
    ALL.get_or_init(|| RwLock::new(load()))
}

fn load() -> Vec<Arc<Descriptor>> {
    let mut v: Vec<Descriptor> = BUILTIN.iter().filter_map(|s| toml::from_str(s).ok()).collect();
    if let Ok(rd) = std::fs::read_dir(crate::config::devices_dir()) {
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x == "toml") {
                if let Some(mut d) = std::fs::read_to_string(e.path()).ok().and_then(|s| toml::from_str::<Descriptor>(&s).ok()) {
                    d.installed = true;
                    match v.iter().position(|o| o.id == d.id) {
                        Some(i) if v[i].version < d.version => v[i] = d,
                        Some(_) => {}
                        None => v.push(d),
                    }
                }
            }
        }
    }
    v.into_iter().map(Arc::new).collect()
}

pub fn reload() {
    *store().write().unwrap() = load();
}

pub fn all() -> Vec<Arc<Descriptor>> {
    store().read().unwrap().clone()
}

pub fn find(vid: u16, pid: u16) -> Option<Arc<Descriptor>> {
    let k = format!("{vid:04X}:{pid:04X}");
    store().read().unwrap().iter().find(|d| d.matches.iter().any(|m| m.eq_ignore_ascii_case(&k))).cloned()
}

pub fn parse(s: &str) -> Option<Descriptor> {
    toml::from_str(s).ok()
}
