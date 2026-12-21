//! Recording and replaying device traffic.
//!
//! `stipple --record <folder>` saves every report each driver sends and
//! receives, one text file per device link:
//!
//! ```text
//! # 046D:0AB5 G733
//! > 11 FF 00 1B 00 01 00 ...     what Stipple wrote
//! < 11 FF 00 1B 04 00 00 ...     what came back (answers and events)
//! ```
//!
//! A `Replay` built from such a file stands in for the device: each write is
//! matched to the same request in the recording and gets the reports that
//! followed it. That lets the real drivers run against devices nobody has
//! plugged in, in `cargo test`. A request the recording never saw gets no
//! answer, exactly as a device that stays quiet.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Turns recording on for every link opened from now on.
pub fn record_to(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let _ = DIR.set(dir.to_path_buf());
    Ok(())
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    s.split_whitespace().map(|b| u8::from_str_radix(b, 16).ok()).collect()
}

pub struct Recorder {
    path: PathBuf,
    lines: RefCell<Vec<String>>,
    last_in: Cell<Option<usize>>,
}

impl Recorder {
    pub fn start(name: &str) -> Option<Recorder> {
        let dir = DIR.get()?;
        let file: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
        // a device restarted or a second slot on one receiver: a file of its own
        static TAKEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        let mut taken = TAKEN.lock().unwrap();
        let path = (1..).map(|n| dir.join(if n == 1 { format!("{file}.rec") } else { format!("{file}-{n}.rec") })).find(|p| !taken.contains(p)).unwrap();
        taken.push(path.clone());
        drop(taken);
        let r = Recorder {
            path,
            lines: RefCell::new(vec![format!("# {name}"), format!("# recorded by Stipple {}", env!("CARGO_PKG_VERSION"))]),
            last_in: Cell::new(None),
        };
        crate::trace!("recording {name} to {}", r.path.display());
        Some(r)
    }

    pub fn sent(&self, d: &[u8]) {
        self.push(format!("> {}", hex(d)));
    }

    pub fn received(&self, d: &[u8]) {
        self.push(format!("< {}", hex(d)));
        self.last_in.set(Some(self.lines.borrow().len() - 1));
    }

    pub fn redact_last(&self, range: std::ops::Range<usize>) {
        let Some(i) = self.last_in.get() else { return };
        let mut l = self.lines.borrow_mut();
        if let Some(mut d) = l[i].strip_prefix("< ").and_then(unhex) {
            for b in d.iter_mut().skip(range.start).take(range.len()) {
                *b = 0;
            }
            l[i] = format!("< {}", hex(&d));
        }
    }

    fn push(&self, line: String) {
        let n = {
            let mut l = self.lines.borrow_mut();
            l.push(line);
            l.len()
        };
        // a long session is saved as it goes, not only at the end
        if n % 200 == 0 {
            self.save();
        }
    }

    fn save(&self) {
        let mut s = self.lines.borrow().join("\n");
        s.push('\n');
        let _ = std::fs::write(&self.path, s);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.save();
    }
}

pub struct Replay {
    /// (request, the reports that followed it)
    steps: Vec<(Vec<u8>, Vec<Vec<u8>>)>,
    used: Vec<bool>,
    cursor: usize,
    /// requests the recording has no answer for, shared with the test
    pub unmatched: Arc<Mutex<Vec<Vec<u8>>>>,
    /// every request, in order
    pub asked: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Replay {
    pub fn parse(text: &str) -> Replay {
        let mut steps: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
        for line in text.lines() {
            if let Some(d) = line.strip_prefix("> ").and_then(unhex) {
                steps.push((d, Vec::new()));
            } else if let Some(d) = line.strip_prefix("< ").and_then(unhex) {
                // reports before the first request were events nobody asked for
                if let Some(s) = steps.last_mut() {
                    s.1.push(d);
                }
            }
        }
        let used = vec![false; steps.len()];
        Replay { steps, used, cursor: 0, unmatched: Default::default(), asked: Default::default() }
    }

    /// The reports a device gave the first time it was sent `req` (in
    /// recording order); asked again after that, the last answer it gave.
    pub fn answer(&mut self, req: &[u8]) -> Vec<Vec<u8>> {
        self.asked.lock().unwrap().push(req.to_vec());
        let n = self.steps.len();
        let pick = (self.cursor..n)
            .chain(0..self.cursor)
            .find(|&i| !self.used[i] && self.steps[i].0 == req)
            .or_else(|| (0..n).rev().find(|&i| self.steps[i].0 == req));
        match pick {
            Some(i) => {
                self.used[i] = true;
                self.cursor = i + 1;
                self.steps[i].1.clone()
            }
            None => {
                self.unmatched.lock().unwrap().push(req.to_vec());
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::devices::{Cmd, Ctx, DevState, Kind, Registry};
    use crate::hid::Link;

    const G733: &str = include_str!("../tests/recordings/g733.rec");
    const K10: &str = include_str!("../tests/recordings/k10he.rec");
    const G703_OFF: &str = include_str!("../tests/recordings/g703-off.rec");

    fn ctx() -> Arc<Ctx> {
        Arc::new(Ctx { cfg: Arc::new(Mutex::new(Config::default())), reg: Registry::new(Box::new(|| {})) })
    }

    /// Runs a driver's setup against a recording, then stops it. Returns
    /// what the device page would show and the requests left unanswered.
    fn run(rec: &str, f: impl FnOnce(Link, std::sync::mpsc::Receiver<Cmd>, Arc<Ctx>)) -> (DevState, Vec<Vec<u8>>) {
        run_with(rec, vec![], f).0
    }

    /// The same, with commands for the driver before it stops; also returns
    /// every request it sent.
    fn run_with(rec: &str, cmds: Vec<Cmd>, f: impl FnOnce(Link, std::sync::mpsc::Receiver<Cmd>, Arc<Ctx>)) -> ((DevState, Vec<Vec<u8>>), Vec<Vec<u8>>) {
        let r = Replay::parse(rec);
        let missed = r.unmatched.clone();
        let asked = r.asked.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        for c in cmds {
            tx.send(c).unwrap();
        }
        tx.send(Cmd::Stop).unwrap();
        let c = ctx();
        f(Link::replay(r), rx, c.clone());
        let st = c.reg.snapshot().into_iter().next().expect("the driver published nothing");
        let missed = missed.lock().unwrap().clone();
        let asked = asked.lock().unwrap().clone();
        ((st, missed), asked)
    }

    fn hidpp(rec: &str, idx: u8, vid: u16, pid: u16, conn: &str) -> (DevState, Vec<Vec<u8>>) {
        let desc = crate::descriptor::find(vid, pid);
        let key = format!("{vid:04X}:{pid:04X}");
        let receiver = if idx == 0xFF { String::new() } else { "USB Receiver".into() };
        run(rec, |l, rx, c| crate::drv_hidpp::run(l, idx, key, vid, pid, conn.into(), receiver, desc, rx, c))
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(unhex(&hex(&[0x11, 0xFF, 0x00, 0x0B])), Some(vec![0x11, 0xFF, 0x00, 0x0B]));
        assert_eq!(unhex("11 ZZ"), None);
    }

    #[test]
    fn replay_answers_in_order_then_repeats() {
        let mut r = Replay::parse("# x\n< 99\n> 01\n< 0A\n> 01\n< 0B\n< 0C\n> 02\n");
        assert_eq!(r.answer(&[1]), vec![vec![0x0A]]);
        assert_eq!(r.answer(&[1]), vec![vec![0x0B], vec![0x0C]]);
        assert_eq!(r.answer(&[1]), vec![vec![0x0B], vec![0x0C]]);
        assert_eq!(r.answer(&[2]), Vec::<Vec<u8>>::new());
        assert_eq!(r.answer(&[3]), Vec::<Vec<u8>>::new());
        assert_eq!(*r.unmatched.lock().unwrap(), vec![vec![3]]);
    }

    /// A G703 that is switched off: its receiver answers every request at
    /// once with "not connected". Events must not make the driver ask the
    /// device anything (each answer is an event of its own, and that ran in
    /// circles at hundreds of requests a second).
    #[test]
    fn g703_switched_off_stays_quiet() {
        let off = G703_OFF;
        let desc = crate::descriptor::find(0x046D, 0x4086);
        let ((st, _), asked) = run_with(off, (0..5).map(|_| Cmd::Input).collect(), |l, rx, c| {
            crate::drv_hidpp::run(l, 1, "046D:4086".into(), 0x046D, 0x4086, "Lightspeed".into(), "USB Receiver".into(), desc, rx, c)
        });
        assert!(!st.online);
        assert_eq!(st.status, "Asleep or switched off");
        assert_eq!(asked.len(), 1, "only the ping: {asked:02X?}");
    }

    #[test]
    fn g733_headset() {
        let (st, missed) = hidpp(G733, 0xFF, 0x046D, 0x0AB5, "Wireless");
        eprintln!("G733: {} requests unanswered", missed.len());
        assert!(st.online, "{}", st.status);
        assert_eq!(st.kind, Kind::Headset);
        let b = st.battery.expect("no battery");
        assert!(b.mv > 3000, "{b:?}");
        let h = st.headset.as_ref().expect("no headset page");
        assert_eq!(h.keys.len(), 2, "keys {:?}", h.keys);
        let l = st.light.as_ref().expect("no lighting");
        assert_eq!(l.zones.len(), 2, "zones {:?}", l.zones);
    }

    /// The dongle on its own: it answers the ping, but the headset behind it
    /// is off, so every feature call fails. It must wait, not half set up.
    #[test]
    fn g733_dongle_without_headset() {
        // keep only the ping and its answer
        let lines: Vec<&str> = G733.lines().collect();
        let i = lines.iter().position(|l| l.starts_with("> 11 FF 00 1B 00 00 5A")).expect("no ping in the recording");
        let only = format!("{}\n{}\n", lines[i], lines[i + 1]);
        let (st, _) = hidpp(&only, 0xFF, 0x046D, 0x0AB5, "Wireless");
        assert!(!st.online);
        assert_eq!(st.status, "Asleep or switched off");
        assert!(st.light.is_none() && st.headset.is_none());
    }

    /// The G733's recording with "no such feature" as the answer to every
    /// lookup `gone` picks (by feature ID).
    fn without(gone: impl Fn(u16) -> bool) -> String {
        let mut out = String::new();
        let mut absent = false;
        for l in G733.lines() {
            match unhex(l.get(2..).unwrap_or("")) {
                Some(d) if l.starts_with("> ") && d.len() == 20 => absent = d[..4] == [0x11, 0xFF, 0x00, 0x0B] && gone(u16::from_be_bytes([d[4], d[5]])),
                Some(d) if l.starts_with("< ") && absent => {
                    out += &format!("< {}\n", hex(&[&d[..4], &[0; 16]].concat()));
                    continue;
                }
                _ => {}
            }
            out += l;
            out.push('\n');
        }
        out
    }

    /// A wired Logitech headset (0x0Axx like the wireless ones, no device
    /// file, no battery feature) is set up, not taken for a wireless one
    /// that isn't ready.
    #[test]
    fn wired_headset_without_battery() {
        let rec = without(|f| matches!(f, 0x1000 | 0x1001 | 0x1004 | 0x1F20));
        let (st, _) = hidpp(&rec, 0xFF, 0x046D, 0x0AAA, "Wireless");
        assert!(st.online, "{}", st.status);
        assert!(st.battery.is_none());
        let h = st.headset.as_ref().expect("no headset page");
        assert!(h.eq.is_some() && h.sidetone.is_some());
        assert!(st.light.is_some(), "no lighting");
    }

    /// A wireless headset without a device file whose dongle answers the ping
    /// for it while it's off: wait for it, whatever its product ID.
    #[test]
    fn unknown_dongle_without_headset() {
        let lines: Vec<&str> = G733.lines().collect();
        let i = lines.iter().position(|l| l.starts_with("> 11 FF 00 1B 00 00 5A")).expect("no ping in the recording");
        let (st, _) = hidpp(&format!("{}\n{}\n", lines[i], lines[i + 1]), 0xFF, 0x046D, 0x0AAA, "Wireless");
        assert!(!st.online);
        assert_eq!(st.status, "Asleep or switched off");
    }

    /// The same dongle saying "absent" to every feature instead: set up with
    /// nothing, but looked up again at the next check, not left like that.
    #[test]
    fn device_with_nothing_is_looked_up_again() {
        let pings = |rec: &str, pid: u16| {
            let desc = crate::descriptor::find(0x046D, pid);
            let (_, asked) = run_with(rec, vec![Cmd::Poll], |l, rx, c| crate::drv_hidpp::run(l, 0xFF, "x".into(), 0x046D, pid, "Wireless".into(), String::new(), desc, rx, c));
            asked.iter().filter(|a| a[2] == 0 && a[3] == 0x1B).count()
        };
        assert_eq!(pings(&without(|_| true), 0x0AAA), 2);
        assert_eq!(pings(G733, 0x0AB5), 1, "a device that is set up isn't set up again");
    }

    /// A Keychron Link's own answers (0xB2 once per entry of `on`, 0xB3).
    fn receiver(on: &[u8]) -> String {
        let line = |dir: char, d: &[u8], n: usize| {
            let mut v = d.to_vec();
            v.resize(n, 0);
            format!("{dir} {}\n", hex(&v))
        };
        let mut s = String::new();
        for &o in on {
            s += &line('>', &[0, 0xB2], 33);
            s += &line('<', &[0xB2, o, 0x34, 0x34, 0xA1, 0x0E, 1], 32);
        }
        s += &line('>', &[0, 0xB3], 33);
        s += &line('<', &[&[0xB3], &b"d.3.0 Jun  7 2024"[..]].concat(), 32);
        s
    }

    fn link(rec: &str, cmds: Vec<Cmd>) -> DevState {
        run_with(rec, cmds, |l, rx, c| crate::drv_via::run(l, "3434:D030".into(), 0x3434, 0xD030, "Keychron Link".into(), None, rx, c)).0 .0
    }

    /// The K10 HE over its receiver, with the firmware of today: shown as the
    /// keyboard it is, with a word on why there are no settings.
    #[test]
    fn keychron_link_without_settings() {
        let st = link(&receiver(&[1]), vec![]);
        assert!(!st.online && st.limited);
        assert_eq!((st.name.as_str(), st.link.as_str()), ("K10 HE", "Keychron Link"));
        assert_eq!((st.vid, st.pid), (0x3434, 0x0EA1));
        assert!(st.status.contains("USB-C cable"), "{}", st.status);
        let st = link(&receiver(&[0]), vec![]);
        assert!(!st.online && !st.limited);
        assert!(st.status.starts_with("Asleep"), "{}", st.status);
    }

    /// With a firmware that passes VIA on: set up in full, and noticed when
    /// the keyboard goes to sleep afterwards.
    #[test]
    fn keychron_link_with_settings() {
        let st = link(&(receiver(&[1]) + K10), vec![]);
        assert!(st.online, "{}", st.status);
        assert!(st.meta.contains(&"3434:0EA1".to_string()), "{:?}", st.meta);
        assert!(st.keyboard.as_ref().is_some_and(|k| k.analog.is_some()));
        let st = link(&(receiver(&[1, 1, 0]) + K10), vec![Cmd::Poll]);
        assert!(st.online, "still there: {}", st.status);
        let st = link(&(receiver(&[1, 0]) + K10), vec![Cmd::Poll]);
        assert!(!st.online && st.status.starts_with("Asleep"), "{}", st.status);
    }
    #[test]
    fn k10_he_keyboard() {
        let desc = crate::descriptor::find(0x3434, 0x0EA1);
        let (st, missed) = run(K10, |l, rx, c| crate::drv_via::run(l, "3434:0EA1".into(), 0x3434, 0x0EA1, "Keychron K10 HE".into(), desc, rx, c));
        eprintln!("K10 HE: {} requests unanswered", missed.len());
        assert!(st.online, "{}", st.status);
        let kb = st.keyboard.as_ref().expect("no keyboard page");
        assert!(kb.layout.len() >= 100, "{} keys", kb.layout.len());
        assert!(kb.analog.is_some(), "no analog profile");
        assert_eq!(kb.layers, 4);
        assert_eq!(kb.keymap.len(), kb.layers as usize * kb.rows as usize * kb.cols as usize, "keymap size");
    }
}
