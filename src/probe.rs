//! `stipple --probe`: read-only dump of every HID device and what our
//! protocol drivers can learn from it. Nothing is written to any device
//! except read requests.

use crate::hid::{self, Link, PhysDev};
use crate::hidpp::{self, feat, Hidpp};
use crate::via::{self, Via};
use hidapi::HidApi;
use std::fmt::Write as _;

pub fn run() -> String {
    probe(false)
}

/// HID++ software id of the probe, so it can run next to the drivers.
const PROBE_SW: u8 = 0x0C;

/// The probe as a file to share: what every device reports about itself,
/// without serial numbers. Only reads are sent to the devices.
pub fn report() -> String {
    let mut o = String::new();
    let _ = writeln!(o, "Stipple {} device report, {} UTC", env!("CARGO_PKG_VERSION"), date_text(crate::winsys::now_secs()));
    let _ = writeln!(o, "Serial numbers are left out. This file stays on your PC until you send it to someone.\n");
    o.push_str(&probe(true));
    o
}

/// Where a report goes by default: Stipple's folder, reports, dated.
pub fn report_path() -> std::path::PathBuf {
    let d = date_text(crate::winsys::now_secs()).replace(['-', ':', ' '], "");
    free_name(&crate::config::dir().join("reports"), &format!("device-report-{d}"))
}

/// `name`.txt in `dir`, numbered when there is one already.
fn free_name(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    (1..).map(|n| dir.join(if n == 1 { format!("{name}.txt") } else { format!("{name}-{n}.txt") })).find(|p| !p.exists()).unwrap()
}

pub fn save_report(path: &std::path::Path) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(path, report()).map_err(|e| format!("{}: {e}", path.display()))
}

/// "2026-12-10 14:05" (UTC) from Unix seconds.
fn date_text(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let (h, m) = ((secs % 86_400) / 3600, (secs % 3600) / 60);
    // civil date from days since 1970 (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}")
}

fn probe(private: bool) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "XInput controllers: {}", crate::drv_pad::xinput_report());
    let mut api = match { #[allow(deprecated)] HidApi::new_without_enumerate() } {
        Ok(a) => a,
        Err(e) => return format!("hidapi: {e}\n"),
    };
    let devs = hid::enumerate(&mut api);
    let _ = writeln!(o, "Stipple {} device probe\n", env!("CARGO_PKG_VERSION"));
    for d in &devs {
        let serial = if private && !d.serial.is_empty() { "(left out)".to_string() } else { format!("{:?}", d.serial) };
        let _ = writeln!(o, "{:04X}:{:04X}  {} / {}  serial={serial} rel={:04X}", d.vid, d.pid, d.manufacturer, d.product, d.release);
        for i in &d.ifaces {
            let _ = writeln!(o, "    MI_{:02} page {:04X} usage {:04X}", i.interface, i.usage_page, i.usage);
            // what a headset's media / telephony keys mean
            if matches!(i.usage_page, 0x0B | 0x0C) {
                let mut buf = [0u8; 4096];
                if let Ok(n) = api.open_path(&i.path).and_then(|h| h.get_report_descriptor(&mut buf)) {
                    let _ = writeln!(o, "      descriptor {:02X?}", &buf[..n]);
                }
            }
        }
    }
    let _ = writeln!(o);
    for d in &devs {
        if d.vid == 0x046D && (d.has_page(0xFF00) || d.has_page(0xFF43)) {
            probe_logitech(&api, d, &mut o);
        }
        if d.has_usage(via::VIA_PAGE, via::VIA_USAGE) {
            probe_via(&api, d, &mut o);
        }
    }
    o
}

pub fn hidpp_paths(d: &PhysDev) -> Option<(std::ffi::CString, Vec<std::ffi::CString>)> {
    let reads: Vec<_> = d.ifaces.iter().filter(|i| i.usage_page == 0xFF00 || i.usage_page == 0xFF43).map(|i| i.path.clone()).collect();
    let long = d
        .ifaces
        .iter()
        .find(|i| (i.usage_page == 0xFF00 && i.usage == 2) || (i.usage_page == 0xFF43 && i.usage == 0x0202))
        .or_else(|| d.ifaces.iter().find(|i| i.usage_page == 0xFF00 || i.usage_page == 0xFF43))?;
    Some((long.path.clone(), reads))
}

fn probe_logitech(api: &HidApi, d: &PhysDev, o: &mut String) {
    let _ = writeln!(o, "== HID++ {:04X}:{:04X} {}", d.vid, d.pid, d.product);
    let Some((w, reads)) = hidpp_paths(d) else { return };
    if let (Some(short), true) = (d.find(0xFF00, 1), d.has_usage(0xFF00, 2)) {
        if let Some(l) = Link::open(api, &short.path, &reads, None) {
            for q in [
                [0x10u8, 0xFF, 0x81, 0x02, 0, 0, 0],
                [0x10, 0xFF, 0x83, 0xB5, 0x20, 0, 0],
                [0x10, 0xFF, 0x83, 0xB5, 0x40, 0, 0],
                [0x10, 0xFF, 0x81, 0xF1, 0x01, 0, 0],
                [0x10, 0xFF, 0x81, 0xF1, 0x02, 0, 0],
            ] {
                l.write(&q);
                let r = l.wait(std::time::Duration::from_millis(500), |r| {
                    r.len() > 3 && r[1] == 0xFF && (r[2] == q[2] || r[2] == 0x8F) && r[3] == q[3]
                });
                let _ = writeln!(o, "  receiver reg {:02X} {:02X} {:02X}: {:02X?}", q[2], q[3], q[4], r);
            }
            let _ = writeln!(o, "  receiver unsolicited: {:02X?}", l.take_unsolicited());
        }
    }
    for idx in [0xFFu8, 1, 2, 3] {
        let Some(link) = Link::open(api, &w, &reads, None) else {
            let _ = writeln!(o, "   cannot open");
            return;
        };
        let mut h = Hidpp::new(link, idx);
        h.sw = PROBE_SW;
        let mut pr = h.ping();
        if idx == 1 && pr.is_err() {
            for _ in 0..3 {
                pr = h.request_t(0, 1, &[0, 0, 0x5A], std::time::Duration::from_millis(2500)).map(|r| (r[0], r[1]));
                if pr.is_ok() {
                    break;
                }
            }
        }
        match pr {
            Ok((maj, min)) => {
                let _ = writeln!(o, "  index {idx:#04X}: HID++ {maj}.{min}");
                if maj < 2 {
                    continue;
                }
            }
            Err(e) => {
                let _ = writeln!(o, "  index {idx:#04X}: {e:?}");
                continue;
            }
        }
        if let Ok(fs) = h.all_features() {
            for (id, i, ty, ver) in fs {
                let _ = writeln!(o, "     [{i:2}] {id:04X} {:<20} type {ty:02X} v{ver}", hidpp::feature_name(id));
            }
        }
        let _ = writeln!(o, "     name: {:?}", h.name());
        let _ = writeln!(o, "     firmware: {:?}", h.firmware());
        let _ = writeln!(o, "     battery: {:?}", h.battery());
        if h.has(feat::ADJUSTABLE_DPI) {
            let _ = writeln!(o, "     dpi: {:?}", h.dpi());
        }
        if h.has(feat::REPORT_RATE) {
            let _ = writeln!(o, "     report rate: {:?}", h.report_rate());
        }
        if h.has(feat::ONBOARD_PROFILES) {
            let _ = writeln!(o, "     onboard mode: {:?}", h.onboard_mode());
            let _ = writeln!(o, "     onboard info: {:02X?}", h.call(feat::ONBOARD_PROFILES, 0, &[]));
            let _ = writeln!(o, "     onboard current: {:02X?}", h.call(feat::ONBOARD_PROFILES, 4, &[]));
            let _ = writeln!(o, "     onboard dpi index: {:02X?}", h.call(feat::ONBOARD_PROFILES, 11, &[]));
            for (sec, off) in [(0u16, 0u16), (1, 0), (1, 16), (1, 32), (1, 48), (1, 64), (1, 80), (1, 96), (1, 240)] {
                let r = h.call(feat::ONBOARD_PROFILES, 5, &[(sec >> 8) as u8, sec as u8, (off >> 8) as u8, off as u8]);
                let _ = writeln!(o, "     memory {sec:04X}+{off:03}: {:02X?}", r);
            }
            if let Ok(size) = h.sector_size() {
                for sec in [0u16, 1, 2] {
                    match h.read_sector(sec, size) {
                        Ok(s) if sec == 0 => {
                            let _ = writeln!(o, "     sector {sec:04X} ({size} bytes): crc {}", if crate::hidpp::sector_ok(&s) { "ok" } else { "bad" });
                        }
                        Ok(s) => {
                            let le = |i: usize| u16::from_le_bytes([s[i], s[i + 1]]);
                            let _ = writeln!(o, "     sector {sec:04X} ({size} bytes): crc {}, light timers {} s / {} s", if crate::hidpp::sector_ok(&s) { "ok" } else { "bad" }, le(28), le(30));
                        }
                        Err(e) => {
                            let _ = writeln!(o, "     sector {sec:04X}: {e:?}");
                        }
                    }
                }
            }
        }
        if h.has(feat::SIDETONE) {
            let _ = writeln!(o, "     sidetone: {:?}", h.sidetone());
        }
        if h.has(feat::EQUALIZER) {
            let _ = writeln!(o, "     eq info: {:02X?}", h.call(feat::EQUALIZER, 0, &[]));
            let _ = writeln!(o, "     eq freqs 0: {:02X?}", h.call(feat::EQUALIZER, 1, &[0]));
            let _ = writeln!(o, "     eq freqs 7: {:02X?}", h.call(feat::EQUALIZER, 1, &[7]));
            let _ = writeln!(o, "     eq gains: {:02X?}", h.call(feat::EQUALIZER, 2, &[0]));
        }
        if h.has(feat::COLOR_LED_EFFECTS) {
            let info = h.call(feat::COLOR_LED_EFFECTS, 0, &[]);
            let _ = writeln!(o, "     led info: {:02X?}", info);
            if let Ok(info) = info {
                for z in 0..info[0].min(4) {
                    let zi = h.call(feat::COLOR_LED_EFFECTS, 1, &[z]);
                    let _ = writeln!(o, "       zone {z}: {:02X?}", zi);
                    if let Ok(zi) = zi {
                        for e in 0..zi[3].min(12) {
                            let _ = writeln!(o, "         effect {e}: {:02X?}", h.call(feat::COLOR_LED_EFFECTS, 2, &[z, e]));
                        }
                    }
                    let _ = writeln!(o, "       zone {z} current: {:02X?}", h.call(feat::COLOR_LED_EFFECTS, 0x0E, &[z]));
                }
            }
            let _ = writeln!(o, "     led control: {:02X?}", h.call(feat::COLOR_LED_EFFECTS, 7, &[]));
        }
        if h.has(0x8010) {
            let _ = writeln!(o, "     g-keys count: {:02X?}", h.call(0x8010, 0, &[]));
            let _ = writeln!(o, "     g-keys layout: {:02X?}", h.call(0x8010, 1, &[]));
        }
        if h.has(feat::RGB_EFFECTS) {
            let info = h.call(feat::RGB_EFFECTS, 0, &[0xFF, 0xFF, 0]);
            let _ = writeln!(o, "     rgb effects info: {:02X?}", info);
            if let Ok(info) = info {
                for z in 0..info[2].min(4) {
                    let zi = h.call(feat::RGB_EFFECTS, 0, &[z, 0xFF, 0]);
                    let _ = writeln!(o, "       zone {z}: {:02X?}", zi);
                    if let Ok(zi) = zi {
                        for e in 0..zi[4].min(12) {
                            let _ = writeln!(o, "         effect {e}: {:02X?}", h.call(feat::RGB_EFFECTS, 0, &[z, e, 0]));
                        }
                    }
                }
            }
            let _ = writeln!(o, "     rgb sw control: {:02X?}", h.call(feat::RGB_EFFECTS, 5, &[0]));
            let _ = writeln!(o, "     rgb power timers [sel, flags, dim s, off s]: {:02X?}", h.call(feat::RGB_EFFECTS, 7, &[0, 0, 0]));
        }
        if h.has(0x8110) {
            let _ = writeln!(o, "     button spy count: {:02X?}", h.call(0x8110, 0, &[]));
            let _ = writeln!(o, "     button remapping: {:02X?}", h.call(0x8110, 3, &[]));
        }
        if h.has(feat::REPROG_V4) {
            if let Ok(c) = h.controls() {
                for (cid, fl, add) in c {
                    let _ = writeln!(o, "     control cid {cid:#06X} flags {fl:#04X} add {add:#04X}");
                }
            }
        }
        let un = h.link.take_unsolicited();
        if !un.is_empty() {
            let _ = writeln!(o, "     unsolicited: {:02X?}", un);
        }
    }
    let _ = writeln!(o);
}

fn probe_via(api: &HidApi, d: &PhysDev, o: &mut String) {
    let _ = writeln!(o, "== VIA {:04X}:{:04X} {}", d.vid, d.pid, d.product);
    let i = d.find(via::VIA_PAGE, via::VIA_USAGE).unwrap();
    let Some(link) = Link::open(api, &i.path, &[i.path.clone()], None) else {
        let _ = writeln!(o, "   cannot open");
        return;
    };
    let v = Via::guest(link);
    if crate::drv_via::is_keychron_link(d.vid, d.pid) {
        let paired = v.receiver_paired().map(|(on, vid, pid)| format!("{vid:04X}:{pid:04X}, {}", if on { "connected" } else { "asleep or off" }));
        let _ = writeln!(o, "   receiver firmware: {}", v.receiver_firmware().unwrap_or_else(|| "no answer".into()));
        let _ = writeln!(o, "   paired keyboard: {}", paired.unwrap_or_else(|| "no answer".into()));
    }
    let proto = v.protocol_version();
    let _ = writeln!(o, "   via protocol: {proto:?}");
    if proto.is_none() {
        // every VIA firmware answers that one; the rest would only time out
        let _ = writeln!(o);
        return;
    }
    let _ = writeln!(o, "   layers: {:?}", v.layer_count());
    let _ = writeln!(o, "   keychron firmware: {:?}", v.kc_firmware());
    let _ = writeln!(o, "   keychron features: {:?}", v.kc_features());
    let _ = writeln!(o, "   default layer: {:?}", v.kc_default_layer());
    let _ = writeln!(o, "   wireless timers (backlight off, deep sleep, matrix scan; seconds): {:?}", v.kc_lpm());
    for id in 1..=4u8 {
        let _ = writeln!(o, "   rgb matrix value {id}: {:02X?}", v.custom_get(via::CH_RGB_MATRIX, id).map(|r| [r[3], r[4], r[5]]));
    }
    if let Some(n) = v.layer_count() {
        let km = v.keymap(n, 6, 21);
        if let Some(km) = &km {
            for l in 0..n as usize {
                let row: Vec<String> = km[l * 126..l * 126 + 21].iter().map(|k| format!("{k:04X}")).collect();
                let _ = writeln!(o, "   layer {l} row 0: {}", row.join(" "));
            }
        } else {
            let _ = writeln!(o, "   keymap: read failed");
        }
    }
    let _ = writeln!(o, "   analog version: {:02X?}", v.am(via::am::VERSION, &[]).map(|r| r[2]));
    if let Some((cur, n, size, okmc, socd)) = v.am_profiles() {
        let _ = writeln!(o, "   analog profiles: current {cur} of {n}, {size} bytes, okmc {okmc}, socd {socd}");
        if let Some(raw) = v.am_profile_raw(cur, size) {
            if let Some(p) = via::AnalogProfile::parse(&raw, okmc as usize, socd as usize) {
                let _ = writeln!(o, "   profile {cur} '{}': global {:?}", p.name, p.global);
                let _ = writeln!(o, "   W key (2,2): {:?}  A (3,1): {:?}", p.key(2, 2), p.key(3, 1));
                let modes: Vec<u8> = p.keys.iter().map(|k| k.mode).collect();
                let _ = writeln!(o, "   per-key modes: {:?}", modes);
                let _ = writeln!(o, "   socd: {:?}", p.socd);
            }
        }
    }
    let _ = writeln!(o);
}

/// `--listen <seconds>`: log every vendor report from Logitech receivers
/// (no writes at all).
pub fn listen(secs: u64) -> String {
    let mut api = { #[allow(deprecated)] HidApi::new_without_enumerate() }.unwrap();
    let devs = hid::enumerate(&mut api);
    let mut links = Vec::new();
    for d in &devs {
        if d.vid == 0x046D {
            // every channel except mice and keyboards (Windows holds those):
            // HID++, media keys (0x0C), telephony (0x0B, a headset's mute button)
            for i in d.ifaces.iter().filter(|i| !(i.usage_page == 1 && matches!(i.usage, 2 | 6))) {
                if let Ok(r) = api.open_path(&i.path) {
                    links.push((format!("{:04X} p{:04X}", d.pid, i.usage_page), r));
                }
            }
        }
    }
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let t0 = std::time::Instant::now();
    for (name, r) in links {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            loop {
                if let Ok(n) = r.read_timeout(&mut buf, 1000) {
                    if n > 0 {
                        let _ = tx.send(format!("{:8.3}s {name} {:02X?}", t0.elapsed().as_secs_f32(), &buf[..n]));
                    }
                }
            }
        });
    }
    let mut o = String::new();
    let end = t0 + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < end {
        if let Ok(l) = rx.recv_timeout(std::time::Duration::from_millis(500)) {
            o.push_str(&l);
            o.push('\n');
        }
    }
    o
}

/// `--call <vid:pid> <index> <feature> <fn> [bytes…]` (all hex): send one
/// HID++ 2.0 request and print the reply. A protocol-work tool; unlike
/// --probe it can write, so it is never run by the app itself.
pub fn call(args: &[String]) -> String {
    let hex = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    let usage = "usage: --call <vid:pid> <device index> <feature> <function> [bytes…], all hex\n".to_string();
    let (Some(vp), Some(idx), Some(f), Some(func)) = (args.first(), args.get(1).and_then(|s| hex(s)), args.get(2).and_then(|s| hex(s)), args.get(3).and_then(|s| hex(s))) else {
        return usage;
    };
    let Some((v, p)) = vp.split_once(':').and_then(|(v, p)| Some((hex(v)? as u16, hex(p)? as u16))) else { return usage };
    let bytes: Vec<u8> = args[4..].iter().filter_map(|s| hex(s)).map(|b| b as u8).collect();
    let mut api = match { #[allow(deprecated)] HidApi::new_without_enumerate() } {
        Ok(a) => a,
        Err(e) => return format!("hidapi: {e}\n"),
    };
    let devs = hid::enumerate(&mut api);
    let Some(d) = devs.iter().find(|d| d.vid == v && d.pid == p && (d.has_page(0xFF00) || d.has_page(0xFF43))) else { return format!("{vp} not found\n") };
    let Some((w, reads)) = hidpp_paths(d) else { return "no HID++ interface\n".into() };
    let Some(link) = Link::open(&api, &w, &reads, None) else { return "cannot open\n".into() };
    let mut h = Hidpp::new(link, idx as u8);
    format!("{:04X} fn{func:X} {:02X?} -> {:02X?}\n", f, bytes, h.call(f as u16, func as u8, &bytes))
}

/// A Logitech HID++ 2.0 device as the firmware commands see it.
struct LogiDev {
    name: String,
    vid: u16,
    /// the product ID it's reachable under now
    pid: u16,
    /// on its cable (HID++ index 0xFF), not behind a receiver
    wired: bool,
    firmware: String,
    info: hidpp::FwInfo,
}

/// Every Logitech HID++ 2.0 device that answers, with its firmware
/// information. Read requests only. Problems are written to `o`.
fn logitech_devices(o: &mut String) -> Vec<LogiDev> {
    let mut out = Vec::new();
    let mut api = match { #[allow(deprecated)] HidApi::new_without_enumerate() } {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(o, "hidapi: {e}");
            return out;
        }
    };
    let devs = hid::enumerate(&mut api);
    for d in devs.iter().filter(|d| d.vid == 0x046D && (d.has_page(0xFF00) || d.has_page(0xFF43))) {
        let Some((w, reads)) = hidpp_paths(d) else { continue };
        let receiver = d.product.to_lowercase().contains("receiver");
        let slots: Vec<u8> = if receiver { (1..=6).collect() } else { vec![0xFF] };
        for idx in slots {
            let Some(link) = Link::open(&api, &w, &reads, None) else { continue };
            let mut h = Hidpp::new(link, idx);
            // a sleeping mouse answers late
            let pr = h.ping().or_else(|_| h.request_t(0, 1, &[0, 0, 0x5A], std::time::Duration::from_millis(2500)).map(|r| (r[0], r[1])));
            if !matches!(pr, Ok((maj, _)) if maj >= 2) {
                continue;
            }
            let name = h.name().unwrap_or_else(|_| d.product.clone());
            let info = match h.fw_info() {
                Ok(i) => i,
                Err(e) => {
                    let _ = writeln!(o, "{name}: no firmware information ({e:?})\n");
                    continue;
                }
            };
            let fw = h.firmware().unwrap_or_default();
            let firmware = info.app_entity.and_then(|i| fw.get(i as usize)).map(|f| f.1.clone()).unwrap_or_default();
            // through a receiver it's reachable under its wireless ID
            let pid = if idx == 0xFF { d.pid } else { info.models.first().copied().unwrap_or(d.pid) };
            out.push(LogiDev { name, vid: d.vid, pid, wired: idx == 0xFF, firmware, info });
        }
    }
    out
}

/// The plan for one device: against the packages on this PC, or `depot`.
fn plan_for(d: &LogiDev, depot: Option<&std::path::Path>) -> crate::dfu::Plan {
    let t = crate::dfu::Target { name: &d.name, vid: d.vid, pid: d.pid, firmware: &d.firmware, info: &d.info };
    match depot {
        Some(path) => {
            let mut ids = d.info.models.clone();
            ids.push(d.pid);
            match crate::dfu::from_file(path, d.vid, &ids) {
                Ok(pkgs) => crate::dfu::plan_with(&t, &pkgs, &[]),
                Err(e) => crate::dfu::plan_with(&t, &[], &[format!("{}: {e}", path.display())]),
            }
        }
        None => crate::dfu::plan(&t),
    }
}

/// `stipple --dfu`: for every Logitech device, the firmware update Stipple
/// would do, checked against Logitech's package on this PC. Read requests
/// only; nothing is sent that changes a device.
/// `depot`: check that .depot file instead of the packages on this PC.
pub fn dfu(depot: Option<&std::path::Path>) -> String {
    let mut o = String::new();
    let devs = logitech_devices(&mut o);
    for d in &devs {
        for line in plan_for(d, depot).lines {
            let _ = writeln!(o, "{line}");
        }
        let _ = writeln!(o);
    }
    if devs.is_empty() {
        o.push_str("No Logitech HID++ 2.0 device answered.\n");
    }
    o
}

/// `stipple --flash`: updates the Logitech device on its USB cable whose
/// package is ready (newer, or the device waits in update mode). With
/// `reinstall` the same version is written again. Prints as it goes.
pub fn flash(reinstall: bool, depot: Option<&std::path::Path>) {
    // also keeps the app from starting while this runs
    if crate::winsys::already_running() {
        println!("Stipple is running and talks to your devices. Quit it first (stipple --quit), then run this again.");
        return;
    }
    let mut o = String::new();
    let devs = logitech_devices(&mut o);
    print!("{o}");
    let mut todo = Vec::new();
    for d in devs.iter().filter(|d| d.wired) {
        let plan = plan_for(d, depot);
        for line in &plan.lines {
            println!("{line}");
        }
        println!();
        if plan.ready || (reinstall && plan.reinstall) {
            todo.push((d, plan));
        }
    }
    let (d, plan) = match todo.len() {
        0 => {
            println!("Nothing to update.{}", if reinstall { "" } else { " (--reinstall writes the same version again.)" });
            return;
        }
        1 => todo.remove(0),
        _ => {
            println!("More than one device could be updated; plug in only the one to update.");
            return;
        }
    };
    let Some(p) = plan.package.as_ref() else { return };
    println!("Updating {} to {} over its cable. Keep it plugged in until this says it's done.", d.name, p.version);
    let r = crate::dfu::flash(d.vid, d.pid, p, &|s, pct| {
        // one line per 10 % while writing
        if !s.starts_with("Writing") || pct % 10 == 0 {
            println!("  {s}");
        }
    });
    match r {
        Ok(running) => println!("Done. {} runs {running} now.", d.name),
        Err(e) => println!("{e}"),
    }
}

/// `--viacall <vid:pid> <bytes…>`, all hex: one raw VIA report and the
/// whole reply, "unhandled" (0xFF) included. Writes what it's given.
pub fn via_call(args: &[String]) -> String {
    let hex = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    let usage = "usage: --viacall <vid:pid> <bytes…>, all hex\n".to_string();
    let Some(vp) = args.first() else { return usage };
    let Some((v, p)) = vp.split_once(':').and_then(|(v, p)| Some((hex(v)? as u16, hex(p)? as u16))) else { return usage };
    let bytes: Vec<u8> = args[1..].iter().filter_map(|s| hex(s)).map(|b| b as u8).collect();
    if bytes.is_empty() {
        return usage;
    }
    let mut api = match { #[allow(deprecated)] HidApi::new_without_enumerate() } {
        Ok(a) => a,
        Err(e) => return format!("hidapi: {e}\n"),
    };
    let devs = hid::enumerate(&mut api);
    let Some(i) = devs.iter().filter(|d| d.vid == v && d.pid == p).find_map(|d| d.find(via::VIA_PAGE, via::VIA_USAGE)) else { return format!("{vp} has no VIA interface\n") };
    let Some(link) = Link::open(&api, &i.path, &[i.path.clone()], None) else { return "cannot open\n".into() };
    let mut msg = [0u8; 33];
    let n = bytes.len().min(32);
    msg[1..1 + n].copy_from_slice(&bytes[..n]);
    link.flush();
    if !link.write(&msg) {
        return "write failed\n".into();
    }
    let c0 = bytes[0];
    let r = link.wait(std::time::Duration::from_millis(800), |r| !r.is_empty() && (r[0] == c0 || r[0] == 0xFF));
    format!("{:02X?}\n-> {:02X?}\n", bytes, r.map(|r| r[..r.len().min(16)].to_vec()))
}

#[cfg(test)]
mod date_tests {
    #[test]
    fn dates() {
        assert_eq!(super::date_text(0), "1970-01-01 00:00");
        assert_eq!(super::date_text(1_796_860_800), "2026-12-10 00:00");
        assert_eq!(super::date_text(951_782_400 + 3_661), "2000-02-29 01:01");
    }

    /// Two reports within a minute don't overwrite each other.
    #[test]
    fn report_names_are_free() {
        let dir = std::env::temp_dir().join(format!("stipple-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(super::free_name(&dir, "r"), dir.join("r.txt"));
        std::fs::write(dir.join("r.txt"), "").unwrap();
        assert_eq!(super::free_name(&dir, "r"), dir.join("r-2.txt"));
        std::fs::remove_file(dir.join("r.txt")).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
