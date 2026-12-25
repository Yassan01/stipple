//! Settings and profiles, stored as plain TOML in %APPDATA%\Stipple.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<i64>),
}

impl Value {
    pub fn int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Float(f) => Some(f.round() as i64),
            Value::Bool(b) => Some(*b as i64),
            _ => None,
        }
    }
    pub fn float(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
    pub fn bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            Value::Int(i) => Some(*i != 0),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn list(&self) -> Option<&[i64]> {
        match self {
            Value::List(l) => Some(l),
            _ => None,
        }
    }
}

pub type Settings = BTreeMap<String, Value>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct App {
    pub autostart: bool,
    pub start_minimized: bool,
    pub close_to_tray: bool,
    pub theme: String,
    pub accent: String,
    pub dots: String,
    pub low_battery: i64,
    pub auto_switch: bool,
    pub switch_toast: bool,
    pub restore_windows: bool,
    pub hidpp: bool,
    pub via: bool,
    pub software_mode: bool,
    pub ghub_warning: bool,
    pub check_updates: bool,
    pub update_url: String,
    pub last_update_check: u64,
    pub active_profile: String,
    /// G HUB's settings were copied in once (at the first start that found them).
    pub ghub_imported: bool,
    /// Install device files without asking: for a newly plugged-in device and
    /// for newer versions of installed ones.
    pub auto_drivers: bool,
    /// VID:PID → when the update list was last searched for a file for it, so
    /// a device nobody has written a file for is looked up once a week.
    pub driver_lookups: BTreeMap<String, u64>,
}

impl Default for App {
    fn default() -> Self {
        App {
            autostart: false,
            start_minimized: false,
            close_to_tray: true,
            theme: "dark".into(),
            accent: "mono".into(),
            dots: "faint".into(),
            low_battery: 15,
            auto_switch: true,
            switch_toast: false,
            restore_windows: true,
            hidpp: true,
            via: true,
            software_mode: true,
            ghub_warning: true,
            check_updates: true,
            update_url: String::new(),
            last_update_check: 0,
            active_profile: "Default".into(),
            ghub_imported: false,
            auto_drivers: true,
            driver_lookups: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    /// Executable names (e.g. "cs2.exe") that switch to this profile.
    pub apps: Vec<String>,
    /// Device key ("046D:4086") → settings.
    pub devices: BTreeMap<String, Settings>,
    /// Windows input settings this profile sets.
    pub windows: Settings,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub app: App,
    #[serde(rename = "profile")]
    pub profiles: Vec<Profile>,
    /// Descriptor ids → versions the user chose to ignore in update checks.
    pub ignored: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            app: App::default(),
            profiles: vec![Profile { name: "Default".into(), ..Default::default() }],
            ignored: BTreeMap::new(),
        }
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Stipple")
}

pub fn devices_dir() -> PathBuf {
    dir().join("devices")
}

impl Config {
    pub fn load() -> Config {
        Config::read(&dir().join("config.toml")).unwrap_or_default()
    }

    /// For the running app, which saves over the file: one it can't read is
    /// moved aside first. The text tells the user where it is now and why.
    pub fn open(p: &Path) -> (Config, Option<String>) {
        let e = match Config::read(p) {
            Ok(c) => return (c, None),
            Err(e) => e,
        };
        let kept = (1..).map(|n| p.with_file_name(format!("config-unreadable-{n}.toml"))).find(|k| !k.exists()).unwrap();
        let place = match std::fs::rename(p, &kept) {
            Ok(()) => format!("Your file is kept as {}.", kept.file_name().unwrap_or_default().display()),
            Err(e) => format!("Your file could not be moved aside: {e}."),
        };
        (Config::default(), Some(format!("Stipple starts with the default settings. {place} {e}")))
    }

    /// The defaults when there is no file yet.
    fn read(p: &Path) -> Result<Config, String> {
        let mut c: Config = match std::fs::read_to_string(p) {
            // the first line names the place: "TOML parse error at line 3, column 5"
            Ok(s) => toml::from_str(&s).map_err(|e| e.to_string().lines().next().unwrap_or_default().to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e.to_string()),
        };
        if c.profiles.is_empty() {
            c.profiles.push(Profile { name: "Default".into(), ..Default::default() });
        }
        if !c.profiles.iter().any(|p| p.name == c.app.active_profile) {
            c.app.active_profile = c.profiles[0].name.clone();
        }
        Ok(c)
    }

    pub fn save(&self) {
        let d = dir();
        let _ = std::fs::create_dir_all(&d);
        if let Ok(s) = toml::to_string_pretty(self) {
            let tmp = d.join("config.toml.tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, d.join("config.toml"));
            }
        }
    }

    pub fn active(&self) -> &Profile {
        self.profiles.iter().find(|p| p.name == self.app.active_profile).unwrap_or(&self.profiles[0])
    }

    pub fn active_mut(&mut self) -> &mut Profile {
        let name = self.app.active_profile.clone();
        let i = self.profiles.iter().position(|p| p.name == name).unwrap_or(0);
        &mut self.profiles[i]
    }

    /// Settings a device should run with: the Default profile, overlaid with
    /// the active profile.
    pub fn device_settings(&self, key: &str) -> Settings {
        let mut s = self.profiles[0].devices.get(key).cloned().unwrap_or_default();
        if self.active().name != self.profiles[0].name {
            if let Some(o) = self.active().devices.get(key) {
                s.extend(o.clone());
            }
        }
        s
    }

    pub fn windows_settings(&self) -> Settings {
        let mut s = self.profiles[0].windows.clone();
        if self.active().name != self.profiles[0].name {
            s.extend(self.active().windows.clone());
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_file_it_cannot_read_is_kept() {
        let d = std::env::temp_dir().join(format!("stipple-test-config-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("config.toml");
        assert!(Config::open(&p).1.is_none(), "no file: the first start");
        let mut old = Config::default();
        old.app.low_battery = 33;
        std::fs::write(&p, toml::to_string_pretty(&old).unwrap()).unwrap();
        let (c, why) = Config::open(&p);
        assert!(c.app.low_battery == 33 && why.is_none() && p.exists());

        // a value of the wrong type, a slip of the pen, and a file that isn't UTF-8
        let broken = [&b"[app]\nlow_battery = \"15\"\n"[..], b"[app\n", b"[app]\naccent = \"\xE9\"\n"];
        for b in broken {
            std::fs::write(&p, b).unwrap();
            let (c, why) = Config::open(&p);
            assert!(c.profiles.len() == 1 && why.is_some_and(|w| w.contains("config-unreadable-")), "it says where the file is");
            std::fs::write(&p, "").unwrap(); // the next save
        }
        let files: Vec<Vec<u8>> = std::fs::read_dir(&d).unwrap().map(|f| std::fs::read(f.unwrap().path()).unwrap()).collect();
        assert!(broken.iter().all(|b| files.iter().any(|f| f == b)), "all three are still there");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
