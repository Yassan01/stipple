//! Moving over from Logitech G HUB: reads its settings (one JSON document in
//! %LOCALAPPDATA%\LGHUB\settings.db, a SQLite file) and copies what Stipple
//! can do into the Default profile. SQLite comes from winsqlite3.dll, which
//! ships with Windows, so this costs no dependency. Read-only: G HUB's files
//! are never written.

use crate::config::{Config, Value};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

fn db_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("LGHUB").join("settings.db"))
}

/// G HUB has been used on this PC.
pub fn available() -> bool {
    db_path().is_some_and(|p| p.is_file())
}

/// The newest settings document from settings.db.
fn read_db() -> Result<String, String> {
    let path = db_path().ok_or("no LOCALAPPDATA")?;
    type Open = unsafe extern "system" fn(*const u8, *mut *mut c_void, i32, *const u8) -> i32;
    type Prepare = unsafe extern "system" fn(*mut c_void, *const u8, i32, *mut *mut c_void, *mut *const u8) -> i32;
    type Step = unsafe extern "system" fn(*mut c_void) -> i32;
    type Blob = unsafe extern "system" fn(*mut c_void, i32) -> *const u8;
    type Bytes = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    type Close = unsafe extern "system" fn(*mut c_void) -> i32;
    unsafe {
        let name: Vec<u16> = "winsqlite3.dll".encode_utf16().chain([0]).collect();
        let lib = LoadLibraryW(name.as_ptr());
        if lib.is_null() {
            return Err("Windows' SQLite (winsqlite3.dll) is missing".into());
        }
        let f = |n: &[u8]| GetProcAddress(lib, n.as_ptr());
        let (Some(open), Some(prepare), Some(step), Some(blob), Some(bytes), Some(fin), Some(close)) = (
            f(b"sqlite3_open_v2\0"),
            f(b"sqlite3_prepare_v2\0"),
            f(b"sqlite3_step\0"),
            f(b"sqlite3_column_blob\0"),
            f(b"sqlite3_column_bytes\0"),
            f(b"sqlite3_finalize\0"),
            f(b"sqlite3_close\0"),
        ) else {
            FreeLibrary(lib);
            return Err("winsqlite3.dll is incomplete".into());
        };
        let (open, prepare, step, blob, bytes, fin, close): (Open, Prepare, Step, Blob, Bytes, Close, Close) =
            (std::mem::transmute(open), std::mem::transmute(prepare), std::mem::transmute(step), std::mem::transmute(blob), std::mem::transmute(bytes), std::mem::transmute(fin), std::mem::transmute(close));
        let file = format!("{}\0", path.display());
        let mut db = std::ptr::null_mut();
        let mut out = Err("G HUB's settings are empty".to_string());
        // SQLITE_OPEN_READONLY
        if open(file.as_ptr(), &mut db, 1, std::ptr::null()) == 0 {
            let mut st = std::ptr::null_mut();
            if prepare(db, b"select file from data order by _id desc limit 1\0".as_ptr(), -1, &mut st, std::ptr::null_mut()) == 0 {
                if step(st) == 100 {
                    let n = bytes(st, 0).max(0) as usize;
                    let p = blob(st, 0);
                    if !p.is_null() && n > 0 {
                        out = Ok(String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned());
                    }
                }
                fin(st);
            } else {
                out = Err("G HUB's settings file has an unknown layout".into());
            }
        } else {
            out = Err("G HUB's settings file could not be opened".into());
        }
        close(db);
        FreeLibrary(lib);
        out
    }
}

/// What the import did, one line per device, for the UI.
/// One G HUB lighting effect as Stipple's settings, without the "light."
/// prefix: effect, and color and brightness where it has them.
fn light_effect(e: &json::J) -> Option<Vec<(String, Value)>> {
    let (name, params) = match e.get("id").and_then(|i| i.str())? {
        "OFF" => ("Off", None),
        "FIXED" => ("Static", e.get("fixedParams")),
        "BREATHING" => ("Breathe", e.get("breathingParams")),
        "CYCLE" => ("Cycle", e.get("cycleParams")),
        _ => return None,
    };
    let mut out = vec![("effect".to_string(), Value::Str(name.into()))];
    if let Some(p) = params {
        if let Some(hex) = p.path(&["color", "hex"]).and_then(|h| h.str()) {
            out.push(("color".into(), Value::Str(hex.trim_start_matches('#').to_ascii_uppercase())));
        }
        if let Some(i) = p.get("intensity").and_then(|i| i.num()) {
            let pct = if i <= 1.0 { i * 100.0 } else { i };
            out.push(("bright".into(), Value::Int(pct.round().clamp(1.0, 100.0) as i64)));
        }
    }
    Some(out)
}

pub fn import(c: &mut Config) -> Result<Vec<String>, String> {
    let doc = read_db()?;
    let root = json::parse(&doc).ok_or("G HUB's settings could not be read")?;
    let cards: HashMap<&str, &json::J> = root.path(&["cards", "cards"]).map(|c| c.arr()).unwrap_or_default().iter().filter_map(|c| Some((c.get("id")?.str()?, c))).collect();
    let profiles = root.path(&["profiles", "profiles"]).map(|p| p.arr()).unwrap_or_default();

    // The profile G HUB used last: the one of the "Desktop" application,
    // unless it was switching per game.
    let apps = root.path(&["applications", "applications"]).map(|a| a.arr()).unwrap_or_default();
    let desktop = apps.iter().find(|a| a.get("name").and_then(|n| n.str()) == Some("APPLICATION_NAME_DESKTOP")).and_then(|a| a.get("applicationId")?.str());
    let last = root.get("profiles/auto_switching/s_last_used_profile").and_then(|v| v.str()).or(desktop);
    let profile = profiles
        .iter()
        .filter(|p| p.get("applicationId").and_then(|a| a.str()) == last)
        .max_by_key(|p| p.get("activeForApplication").and_then(|a| a.bool()) == Some(true))
        .ok_or("G HUB has no profile to import")?;

    // slot → card; settings locked to "all profiles" in G HUB win
    let mut slots: Vec<(String, String)> = Vec::new();
    let mut assign = |a: &json::J| {
        if let (Some(s), Some(c)) = (a.get("slotId").and_then(|v| v.str()), a.get("cardId").and_then(|v| v.str())) {
            slots.retain(|x| x.0 != s);
            slots.push((s.to_string(), c.to_string()));
        }
    };
    profile.get("assignments").map(|a| a.arr()).unwrap_or_default().iter().for_each(&mut assign);
    root.path(&["persistent_features", "assignments"]).map(|a| a.arr()).unwrap_or_default().iter().for_each(&mut assign);

    // G HUB names devices by model ("g703hero"); its built-in cards carry the
    // USB product id: 9b85425b-8c71-4b15-808c-12TT<PID>0000.
    let mut pids: HashMap<String, String> = HashMap::new();
    for p in profiles {
        for a in p.get("assignments").map(|a| a.arr()).unwrap_or_default() {
            let (Some(s), Some(card)) = (a.get("slotId").and_then(|v| v.str()), a.get("cardId").and_then(|v| v.str())) else { continue };
            if let (Some((model, _)), Some(rest)) = (s.split_once('_'), card.strip_prefix("9b85425b-8c71-4b15-808c-12")) {
                if rest.len() == 10 && rest.ends_with("0000") {
                    pids.entry(model.to_string()).or_insert_with(|| rest[2..6].to_ascii_uppercase());
                }
            }
        }
    }

    let mut report = Vec::new();
    let mut models: Vec<&str> = slots.iter().filter_map(|(s, _)| s.split_once('_').map(|x| x.0)).collect();
    models.sort();
    models.dedup();
    for model in models {
        let Some(pid) = pids.get(model) else { continue };
        let key = format!("046D:{pid}");
        let mouse = slots.iter().any(|(s, _)| s == &format!("{model}_mouse_settings"));
        let mut got: Vec<(String, Value)> = Vec::new();
        for (slot, card_id) in slots.iter().filter(|(s, _)| s.starts_with(&format!("{model}_"))) {
            let what = &slot[model.len() + 1..];
            let card = cards.get(card_id.as_str()).copied();
            if let Some(n) = what.strip_prefix('g').and_then(|r| r.strip_suffix("_m1")).and_then(|n| n.parse::<usize>().ok()) {
                // a button; built-in actions are 0f82f693-5b78-4cf5-867e-<kind><code>00000000
                let Some(code) = card_id.strip_prefix("0f82f693-5b78-4cf5-867e-").and_then(|c| c.get(..4)) else { continue };
                let action = if mouse {
                    match code {
                        c if c == format!("02{n:02}") => Some("Default"),
                        "0203" => Some("Middle click"),
                        "0204" => Some("Back"),
                        "0205" => Some("Forward"),
                        "0404" => Some("DPI cycle"),
                        "0907" => Some("Disabled"),
                        _ => None,
                    }
                    .map(|a| (format!("button.{n}"), a))
                } else {
                    match code {
                        "0602" => Some("Mic mute"),
                        "0906" => Some("Battery level"),
                        "0907" => Some("Nothing"),
                        _ => None,
                    }
                    .map(|a| (format!("key.{n}"), a))
                };
                if let Some((k, a)) = action {
                    got.push((k, Value::Str(a.into())));
                }
                continue;
            }
            let Some(card) = card else { continue };
            match what {
                "mouse_settings" => {
                    let Some(m) = card.get("mouseSettings") else { continue };
                    let levels: Vec<i64> = m.path(&["dpiTable", "levels"]).map(|l| l.arr()).unwrap_or_default().iter().filter_map(|v| v.num()).map(|v| v as i64).filter(|&v| v > 0).collect();
                    if !levels.is_empty() {
                        let active = m.path(&["dpiTable", "activeDpi"]).or(m.path(&["dpiTable", "defaultDpi"])).and_then(|v| v.num()).unwrap_or(0.0) as i64;
                        let stage = levels.iter().position(|&l| l == active).unwrap_or(0);
                        got.push(("dpi.stages".into(), Value::List(levels)));
                        got.push(("dpi.stage".into(), Value::Int(stage as i64)));
                    }
                    if let Some(r) = m.path(&["reportRate", "value"]).and_then(|v| v.num()) {
                        got.push(("rate".into(), Value::Int(r as i64)));
                    }
                }
                w if w.starts_with("lighting_setting") => {
                    let effects = card.path(&["firmwareLightingSettings", "effects"]).or(card.path(&["lightingSettings", "effects"])).map(|e| e.arr()).unwrap_or_default();
                    // G HUB has one effect per zone, tagged with the zone's
                    // kind; the device file names Stipple's zones
                    let zones = u16::from_str_radix(pid, 16).ok().and_then(|p| crate::descriptor::find(0x046D, p)).map(|d| d.zones.clone()).unwrap_or_default();
                    let zone_of = |e: &json::J| {
                        let name = match e.get("zoneType").and_then(|z| z.str())? {
                            "ZONE_PRIMARY" => "Primary",
                            "ZONE_BRANDING" => "Logo",
                            _ => return None,
                        };
                        zones.iter().position(|z| z == name)
                    };
                    let parsed: Vec<_> = effects.iter().filter_map(|e| light_effect(e).map(|l| (zone_of(e), l))).collect();
                    let all_same = parsed.windows(2).all(|w| w[0].1 == w[1].1);
                    if !all_same && !parsed.is_empty() && parsed.iter().all(|(z, _)| z.is_some()) {
                        for (z, l) in &parsed {
                            let z = z.unwrap_or(0) + 1;
                            got.extend(l.iter().map(|(k, v)| (format!("light.{z}.{k}"), v.clone())));
                        }
                    } else {
                        // the same on every zone, or zones Stipple can't tell
                        // apart: the first lit one goes on all of them
                        let lit = parsed.iter().find(|(_, l)| !l.iter().any(|(k, v)| k == "effect" && *v == Value::Str("Off".into())));
                        if let Some((_, l)) = lit.or(parsed.first()) {
                            got.extend(l.iter().map(|(k, v)| (format!("light.{k}"), v.clone())));
                        }
                    }
                }
                "equalizer" => {
                    let Some(eq) = card.get("equalizer") else { continue };
                    if eq.get("type").and_then(|t| t.str()) == Some("ADVANCED") {
                        let g: Vec<i64> = eq.get("advanced").map(|a| a.arr()).unwrap_or_default().iter().filter_map(|v| v.num()).map(|v| v.round() as i64).collect();
                        if !g.is_empty() {
                            got.push(("eq".into(), Value::List(g)));
                            got.push(("eq.preset".into(), Value::Str("Custom".into())));
                        }
                    }
                }
                _ => {}
            }
        }
        // power saving is kept outside the profiles: idle time before the
        // lighting dims ("inactivity") and goes dark ("sleep")
        if let Some(ps) = root.get(&format!("lighting/{model}/power_saving")) {
            for (k, id) in [("inactivity", "dim"), ("sleep", "off")] {
                if let Some(s) = ps.path(&[k, "seconds"]).and_then(|v| v.num()).filter(|&s| s >= 0.0) {
                    got.push((format!("sleep.{id}"), Value::Int(s as i64)));
                }
            }
        }
        if got.is_empty() {
            continue;
        }
        let mut what: Vec<&str> = Vec::new();
        for w in got.iter().map(|(k, _)| match k.split('.').next().unwrap_or("") {
                "dpi" => "DPI",
                "rate" => "polling rate",
                "button" | "key" => "buttons",
                "light" => "lighting",
                "eq" => "equalizer",
                "sleep" => "power saving",
                _ => "other",
            }) {
            if !what.contains(&w) {
                what.push(w);
            }
        }
        report.push(format!("{}: {}", model.to_ascii_uppercase(), what.join(", ")));
        let dev = c.profiles[0].devices.entry(key).or_default();
        for (k, v) in got {
            dev.insert(k, v);
        }
    }
    if report.is_empty() {
        return Err("Nothing in G HUB's settings matches a device Stipple knows".into());
    }
    c.app.ghub_imported = true;
    Ok(report)
}

/// Just enough JSON for G HUB's settings document.
pub(crate) mod json {
    #[derive(Debug)]
    pub enum J {
        Null,
        Bool(bool),
        Num(f64),
        Str(String),
        Arr(Vec<J>),
        Obj(Vec<(String, J)>),
    }

    impl J {
        pub fn get(&self, k: &str) -> Option<&J> {
            match self {
                J::Obj(v) => v.iter().find(|(n, _)| n == k).map(|(_, j)| j),
                _ => None,
            }
        }
        pub fn path(&self, p: &[&str]) -> Option<&J> {
            p.iter().try_fold(self, |j, k| j.get(k))
        }
        pub fn arr(&self) -> &[J] {
            match self {
                J::Arr(v) => v,
                _ => &[],
            }
        }
        pub fn str(&self) -> Option<&str> {
            match self {
                J::Str(s) => Some(s),
                _ => None,
            }
        }
        pub fn num(&self) -> Option<f64> {
            match self {
                J::Num(n) => Some(*n),
                _ => None,
            }
        }
        pub fn bool(&self) -> Option<bool> {
            match self {
                J::Bool(b) => Some(*b),
                _ => None,
            }
        }
    }

    pub fn parse(s: &str) -> Option<J> {
        let mut p = P { b: s.as_bytes(), i: 0 };
        let v = p.value(0)?;
        p.ws();
        (p.i == p.b.len()).then_some(v)
    }

    struct P<'a> {
        b: &'a [u8],
        i: usize,
    }

    impl P<'_> {
        fn ws(&mut self) {
            while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
        }

        fn eat(&mut self, c: u8) -> bool {
            self.ws();
            let ok = self.b.get(self.i) == Some(&c);
            self.i += ok as usize;
            ok
        }

        fn value(&mut self, depth: u32) -> Option<J> {
            if depth > 200 {
                return None;
            }
            self.ws();
            match *self.b.get(self.i)? {
                b'{' => {
                    self.i += 1;
                    let mut v = Vec::new();
                    if self.eat(b'}') {
                        return Some(J::Obj(v));
                    }
                    loop {
                        self.ws();
                        let k = self.string()?;
                        if !self.eat(b':') {
                            return None;
                        }
                        v.push((k, self.value(depth + 1)?));
                        if self.eat(b'}') {
                            return Some(J::Obj(v));
                        }
                        if !self.eat(b',') {
                            return None;
                        }
                    }
                }
                b'[' => {
                    self.i += 1;
                    let mut v = Vec::new();
                    if self.eat(b']') {
                        return Some(J::Arr(v));
                    }
                    loop {
                        v.push(self.value(depth + 1)?);
                        if self.eat(b']') {
                            return Some(J::Arr(v));
                        }
                        if !self.eat(b',') {
                            return None;
                        }
                    }
                }
                b'"' => self.string().map(J::Str),
                b't' => self.word(b"true", J::Bool(true)),
                b'f' => self.word(b"false", J::Bool(false)),
                b'n' => self.word(b"null", J::Null),
                _ => {
                    let start = self.i;
                    while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                        self.i += 1;
                    }
                    std::str::from_utf8(&self.b[start..self.i]).ok()?.parse().ok().map(J::Num)
                }
            }
        }

        fn word(&mut self, w: &[u8], v: J) -> Option<J> {
            if self.b[self.i..].starts_with(w) {
                self.i += w.len();
                Some(v)
            } else {
                None
            }
        }

        fn string(&mut self) -> Option<String> {
            if self.b.get(self.i) != Some(&b'"') {
                return None;
            }
            self.i += 1;
            let mut out = Vec::new();
            loop {
                let c = *self.b.get(self.i)?;
                self.i += 1;
                match c {
                    b'"' => return String::from_utf8(out).ok(),
                    b'\\' => {
                        let e = *self.b.get(self.i)?;
                        self.i += 1;
                        let ch = match e {
                            b'n' => '\n',
                            b't' => '\t',
                            b'r' => '\r',
                            b'b' => '\u{8}',
                            b'f' => '\u{c}',
                            b'u' => {
                                let mut u = self.hex4()?;
                                if (0xD800..0xDC00).contains(&u) && self.b[self.i..].starts_with(b"\\u") {
                                    self.i += 2;
                                    let lo = self.hex4()?;
                                    u = 0x10000 + ((u - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF);
                                }
                                char::from_u32(u).unwrap_or('\u{FFFD}')
                            }
                            other => other as char,
                        };
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    _ => out.push(c),
                }
            }
        }

        fn hex4(&mut self) -> Option<u32> {
            let h = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
            self.i += 4;
            u32::from_str_radix(h, 16).ok()
        }
    }
}
