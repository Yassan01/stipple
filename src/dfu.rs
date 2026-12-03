//! Logitech firmware updates over HID++ 2.0. It finds Logitech's own firmware
//! package, checks it against the device, plans the update and, in `flash`,
//! carries it out.
//!
//! How the update itself goes (as fwupd does it, and as G HUB's package is
//! laid out): the device switches to its bootloader through DfuControlSigned
//! (0x00C2, function 1, [01 00 00 00 'D' 'F' 'U']). There it has Dfu (0x00D0)
//! and takes the .dfu image as it is, in 16-byte packets: the first through
//! function 4 (dfuStart), the rest through functions 1, 2, 3, 0, 1, …, each
//! one acknowledged. It checks Logitech's signature at the end, and function 5
//! restarts it into the new firmware.
//!
//! Only `flash` writes to a device; everything above it only reads.

use crate::ghub::json::{self, J};
use crate::hidpp::{feat, Dfu, FwInfo, Hidpp, LONG, SW_ID};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// One block of a .dfu image after its start packet. Each begins with a
/// 16-byte header: type, address (big-endian), length (big-endian).
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    /// code for the flash
    Program { addr: u32, len: u32 },
    /// what the device checks the code against: Logitech's signature
    Check { len: u32 },
    End,
}

#[derive(Clone, Debug)]
pub struct Image {
    /// the 0x0003 entity it replaces (first byte of the start packet)
    pub entity: u8,
    /// product tag of the start packet, e.g. "MPM22_D0"
    pub magic: String,
    pub blocks: Vec<Block>,
    /// 16-byte packets in all, the start packet included
    pub packets: usize,
    /// the code begins with an ARM vector table whose reset vector points
    /// into the code itself (a cross-check of the block header)
    pub reset_inside: Option<bool>,
}

impl Image {
    pub fn program_bytes(&self) -> u32 {
        self.blocks.iter().map(|b| if let Block::Program { len, .. } = b { *len } else { 0 }).sum()
    }
    pub fn check_bytes(&self) -> u32 {
        self.blocks.iter().map(|b| if let Block::Check { len } = b { *len } else { 0 }).sum()
    }
}

/// Reads a .dfu image and checks that it is whole: a start packet, code,
/// a signature and an end packet, with every length adding up.
pub fn parse_image(b: &[u8]) -> Result<Image, String> {
    if b.len() < 64 || b.len() % 16 != 0 {
        return Err(format!("{} bytes isn't a whole number of 16-byte packets", b.len()));
    }
    let magic: String = b[2..12].iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
    if magic.is_empty() || !magic.chars().all(|c| c.is_ascii_graphic()) {
        return Err("the start packet has no product tag".into());
    }
    let be = |o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let mut blocks = Vec::new();
    let mut reset_inside = None;
    let mut pos = 16;
    loop {
        if pos + 16 > b.len() {
            return Err("the image has no end packet".into());
        }
        match b[pos] {
            t @ (0x01 | 0x02) => {
                let (addr, len) = (be(pos + 1), be(pos + 5));
                let data = pos + 16;
                let padded = (len as usize).div_ceil(16) * 16;
                if len == 0 || data + padded > b.len() {
                    return Err(format!("the block at 0x{pos:X} runs past the end"));
                }
                if t == 0x01 {
                    if reset_inside.is_none() && len >= 8 {
                        let rv = u32::from_le_bytes([b[data + 4], b[data + 5], b[data + 6], b[data + 7]]) & !1;
                        reset_inside = Some(rv >= addr && rv < addr.saturating_add(len));
                    }
                    blocks.push(Block::Program { addr, len });
                } else {
                    blocks.push(Block::Check { len });
                }
                pos = data + padded;
            }
            0x03 => {
                blocks.push(Block::End);
                pos += 16;
                if pos != b.len() {
                    return Err(format!("{} bytes follow the end packet", b.len() - pos));
                }
                break;
            }
            t => return Err(format!("unknown block type 0x{t:02X} at 0x{pos:X}")),
        }
    }
    if !blocks.iter().any(|x| matches!(x, Block::Program { .. })) {
        return Err("the image has no code".into());
    }
    if !blocks.iter().any(|x| matches!(x, Block::Check { .. })) {
        return Err("the image isn't signed (no check block)".into());
    }
    Ok(Image { entity: b[0], magic, blocks, packets: b.len() / 16, reset_inside })
}

/// Reads a .depot, the file G HUB downloads from Logitech's update server:
/// 4 magic bytes, the length of a JSON header (u32, little-endian), the header
/// `{"files":[{"name":…,"mode":…},…]}`, then each file in that order as its
/// length (u32, little-endian) and its bytes, up to the last byte.
pub fn read_depot(b: &[u8]) -> Result<Vec<(String, &[u8])>, String> {
    const MAGIC: [u8; 4] = [0x10, 0x01, 0x17, 0x20];
    if b.len() < 8 || b[..4] != MAGIC {
        return Err("not a Logitech .depot file".into());
    }
    let mut pos = 4;
    let mut take = |n: usize, what: &str| -> Result<&[u8], String> {
        if n > b.len() - pos {
            return Err(format!("{what} runs past the end of the file"));
        }
        pos += n;
        Ok(&b[pos - n..pos])
    };
    let len = |x: &[u8]| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize;
    let n = len(take(4, "the header length")?);
    let head = std::str::from_utf8(take(n, "the header")?).map_err(|_| "the header isn't text".to_string())?;
    let head = json::parse(head).ok_or("the header isn't valid JSON")?;
    let names: Vec<&str> = head.get("files").map(|f| f.arr()).unwrap_or(&[]).iter().filter_map(|f| f.get("name")?.str()).collect();
    if names.is_empty() {
        return Err("the header lists no files".into());
    }
    let mut files: Vec<(String, &[u8])> = Vec::new();
    for name in names {
        // names stay relative, inside the package
        if name.is_empty() || name.starts_with(['/', '\\']) || name.contains(':') || name.split(['/', '\\']).any(|p| p == "..") {
            return Err(format!("odd file name {name}"));
        }
        if files.iter().any(|(f, _)| f == name) {
            return Err(format!("{name} is in it twice"));
        }
        let n = len(take(4, name)?);
        files.push((name.to_string(), take(n, name)?));
    }
    if pos != b.len() {
        return Err(format!("{} bytes follow the last file", b.len() - pos));
    }
    Ok(files)
}

/// Where a package was read from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// G HUB's download folder (the files unpacked)
    GHub(PathBuf),
    /// Stipple's own download from Logitech's update server
    Stipple(PathBuf),
    /// a .depot file given on the command line
    File(PathBuf),
}

impl Source {
    pub fn describe(&self) -> String {
        match self {
            Source::GHub(p) => format!("G HUB's copy, {}", p.display()),
            Source::Stipple(p) => format!("downloaded by Stipple from Logitech's update server, {}", p.display()),
            Source::File(p) => p.display().to_string(),
        }
    }
}

/// One firmware in a Logitech package, read and checked.
#[derive(Clone, Debug)]
pub struct Package {
    pub source: Source,
    pub version: String,
    /// product IDs ("046D:C090") with (updatable, force)
    pub ids: Vec<(String, bool, bool)>,
    /// the package only allows the update over the USB cable
    pub usb_only: bool,
    /// the image's file name in the package
    pub file: String,
    pub size: usize,
    pub sha256: String,
    pub image: Image,
    /// the .dfu image itself, as it gets sent
    pub data: Vec<u8>,
}

impl Package {
    fn has(&self, vid: u16, pid: u16) -> bool {
        self.ids.iter().any(|(id, _, _)| *id == format!("{vid:04X}:{pid:04X}"))
    }
    pub fn updatable(&self, vid: u16, pid: u16) -> bool {
        self.ids.iter().any(|(id, up, _)| *up && *id == format!("{vid:04X}:{pid:04X}"))
    }
    /// The bootloader's product ID: the one marked "force", which isn't one of
    /// the IDs the device reports while running.
    pub fn bootloader_id(&self, models: &[u16]) -> Option<&str> {
        self.ids.iter().find(|(id, _, force)| *force && !models.iter().any(|m| id.ends_with(&format!("{m:04X}")))).map(|(id, _, _)| id.as_str())
    }
}

/// Reads one package folder as G HUB keeps it.
pub fn load(dir: &Path) -> Result<Vec<Package>, String> {
    load_with(&|name| std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}")), Source::GHub(dir.to_path_buf()))
}

/// Reads the package inside a .depot file's bytes.
pub fn load_depot(b: &[u8], source: Source) -> Result<Vec<Package>, String> {
    let files = read_depot(b)?;
    load_with(
        &|name| files.iter().find(|(f, _)| f == name).map(|(_, d)| d.to_vec()).ok_or_else(|| format!("the package has no {name}")),
        source,
    )
}

/// A package, wherever its files come from: dfu.json lists the firmware,
/// manifest.json names the files. Each image must match the SHA-256 in
/// dfu.json and be a whole, signed image.
fn load_with(read: &dyn Fn(&str) -> Result<Vec<u8>, String>, source: Source) -> Result<Vec<Package>, String> {
    let read_json = |name: &str| -> Result<J, String> {
        let t = String::from_utf8(read(name)?).map_err(|_| format!("{name} isn't text"))?;
        json::parse(t.trim_start_matches('\u{feff}')).ok_or_else(|| format!("{name} isn't valid JSON"))
    };
    let dfu = read_json("dfu.json")?;
    let manifest = read_json("manifest.json")?;
    let usb_only = dfu.get("startBlockers").map(|b| b.arr().iter().any(|x| x.str() == Some("BLOCKER_CONNECT_USB"))).unwrap_or(false);
    let mut out = Vec::new();
    for c in dfu.get("contents").map(|c| c.arr()).unwrap_or(&[]) {
        let version = c.get("version").and_then(|v| v.str()).unwrap_or("").to_string();
        let key = c.path(&["binaryFileKey", "key"]).and_then(|v| v.str()).ok_or("dfu.json names no image")?;
        let want = c.path(&["binaryFileKey", "hash"]).and_then(|v| v.str()).unwrap_or("").to_lowercase();
        let src = manifest
            .get("resources")
            .map(|r| r.arr())
            .unwrap_or(&[])
            .iter()
            .find(|r| r.get("key").and_then(|k| k.str()) == Some(key))
            .and_then(|r| r.get("src").and_then(|s| s.str()))
            .ok_or_else(|| format!("manifest.json has no file for {key}"))?;
        // a file name only, never a path out of the folder
        if src.contains(['/', '\\']) || src.contains("..") {
            return Err(format!("odd file name {src}"));
        }
        let bytes = read(src)?;
        let got: String = crate::updates::sha256(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if want.len() != 64 || got != want {
            return Err(format!("{src} doesn't match the SHA-256 in dfu.json"));
        }
        let image = parse_image(&bytes).map_err(|e| format!("{src}: {e}"))?;
        let ids = c
            .get("interfaceInfos")
            .map(|i| i.arr())
            .unwrap_or(&[])
            .iter()
            .filter_map(|i| {
                let id = i.get("interfaceId")?.str()?.replace('_', ":").to_uppercase();
                let flag = |k: &str| i.get(k).and_then(|v| v.bool()).unwrap_or(false);
                Some((id, flag("updatable"), flag("force")))
            })
            .collect();
        out.push(Package { source: source.clone(), version, ids, usb_only, file: src.to_string(), size: bytes.len(), sha256: got, image, data: bytes });
    }
    if out.is_empty() {
        return Err("dfu.json lists no firmware".into());
    }
    Ok(out)
}

/// Where G HUB keeps the packages it downloaded.
pub fn ghub_depots() -> PathBuf {
    let pd = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\ProgramData"));
    pd.join("LGHUB").join("depots")
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Every package on this PC for a device (any of its product IDs), newest
/// first: Stipple's own downloads, then G HUB's. Problems with packages that
/// would fit are returned as text.
pub fn find(vid: u16, ids: &[u16]) -> (Vec<Package>, Vec<String>) {
    let (mut found, mut problems) = (Vec::<Package>::new(), Vec::new());
    // only packages that name this device are read in full
    let names_it = |t: &str| {
        let t = t.to_lowercase();
        ids.iter().any(|p| t.contains(&format!("{vid:04x}_{p:04x}")))
    };
    let mut keep = |r: Result<Vec<Package>, String>, what: &Path| match r {
        Ok(pkgs) => {
            for p in pkgs {
                if ids.iter().any(|&m| p.has(vid, m)) && !found.iter().any(|f| f.sha256 == p.sha256) {
                    found.push(p);
                }
            }
        }
        Err(e) => problems.push(format!("{}: {e}", what.display())),
    };
    // Stipple's downloads are named by their SHA-256, checked again here
    for item in std::fs::read_dir(crate::updates::package_dir()).into_iter().flatten().flatten() {
        let path = item.path();
        if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("depot")) {
            continue;
        }
        let Ok(b) = std::fs::read(&path) else { continue };
        if !names_it(&String::from_utf8_lossy(&b)) {
            continue;
        }
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        if hex(&crate::updates::sha256(&b)) != stem {
            keep(Err("it changed after Stipple downloaded it".into()), &path);
            continue;
        }
        keep(load_depot(&b, Source::Stipple(path.clone())), &path);
    }
    for depot in std::fs::read_dir(ghub_depots()).into_iter().flatten().flatten() {
        for item in std::fs::read_dir(depot.path()).into_iter().flatten().flatten() {
            let dir = item.path();
            if !std::fs::read_to_string(dir.join("dfu.json")).is_ok_and(|t| names_it(&t)) {
                continue;
            }
            keep(load(&dir), &dir);
        }
    }
    sort(&mut found);
    (found, problems)
}

fn sort(p: &mut [Package]) {
    p.sort_by(|a, b| crate::updates::version_parts(&b.version).cmp(&crate::updates::version_parts(&a.version)));
}

/// The packages in one .depot file that are for a device, newest first.
pub fn from_file(path: &Path, vid: u16, ids: &[u16]) -> Result<Vec<Package>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut p: Vec<Package> = load_depot(&b, Source::File(path.to_path_buf()))?.into_iter().filter(|p| ids.iter().any(|&m| p.has(vid, m))).collect();
    sort(&mut p);
    Ok(p)
}

/// A device as the plan needs it.
pub struct Target<'a> {
    pub name: &'a str,
    pub vid: u16,
    /// the product ID it's reachable under now (wireless or cable)
    pub pid: u16,
    pub firmware: &'a str,
    pub info: &'a FwInfo,
}

pub struct Plan {
    /// one line for the device page
    pub summary: String,
    /// the whole dry run
    pub lines: Vec<String>,
    /// a package is ready and newer than the device
    pub newer: bool,
    /// the version of the package it checked, if there was one
    pub version: Option<String>,
    /// nothing stands in the way and there is something to do: the package
    /// is newer, or the device waits in update mode
    pub ready: bool,
    /// nothing stands in the way of writing it again (same version)
    pub reinstall: bool,
    /// the package it checked
    pub package: Option<Package>,
}

fn feature_label(f: u16) -> String {
    format!("{} (0x{f:04X})", crate::hidpp::feature_name(f))
}

/// The dry run: what Stipple would check and send to update `t`, without
/// sending anything.
pub fn plan(t: &Target) -> Plan {
    let i = t.info;
    let mut ids = i.models.clone();
    if !ids.contains(&t.pid) {
        ids.push(t.pid);
    }
    let (pkgs, problems) = find(t.vid, &ids);
    plan_with(t, &pkgs, &problems)
}

pub fn plan_with(t: &Target, pkgs: &[Package], problems: &[String]) -> Plan {
    let i = t.info;
    let boot_mode = i.dfu == Dfu::Bootloader;
    let mut l = Vec::new();
    let mut blockers: Vec<String> = Vec::new();
    l.push(format!("{} ({:04X}:{:04X})", t.name, t.vid, t.pid));
    let models: Vec<String> = i.models.iter().map(|m| format!("{m:04X}")).collect();
    let boot = if i.bootloader.is_empty() { String::new() } else { format!(" · bootloader {}", i.bootloader) };
    let fw = if t.firmware.is_empty() { "unknown firmware" } else { t.firmware };
    l.push(format!("  {} {fw}{boot} · product IDs {}", if boot_mode { "In update mode, firmware" } else { "Running" }, models.join(", ")));
    match i.dfu {
        Dfu::Control { feature, ready } => {
            l.push(format!("  Update mode: through {}, {}", feature_label(feature), if ready { "available" } else { "not available right now" }));
            if !ready {
                blockers.push("the device says update mode isn't available right now".into());
            }
            if feature != crate::hidpp::feat::DFU_CONTROL_SIGNED {
                blockers.push(format!("it enters update mode through {}, which Stipple doesn't drive yet", feature_label(feature)));
            }
        }
        Dfu::Bootloader => l.push("  The device is in its bootloader (update mode) now and waits for an image".into()),
        Dfu::Rdfu => blockers.push("it updates through RDFU (0x00D1), which Stipple doesn't speak".into()),
        Dfu::None => blockers.push("it lists no HID++ update feature".into()),
    }
    for p in problems {
        l.push(format!("  Package not usable: {p}"));
    }
    let Some(p) = pkgs.first() else {
        let summary = if i.dfu == Dfu::None {
            "This device has no HID++ firmware update.".to_string()
        } else {
            "No Logitech firmware package for it on this PC yet.".to_string()
        };
        l.push(format!("  {summary}"));
        l.push("  Nothing was sent.".into());
        return Plan { summary, lines: l, newer: false, version: None, ready: false, reinstall: false, package: None };
    };
    let img = &p.image;
    l.push(format!("  Package: firmware {}, {}", p.version, p.source.describe()));
    l.push(format!(
        "  File: {}, {} bytes, SHA-256 matches dfu.json",
        p.file,
        p.size
    ));
    let mut code = Vec::new();
    for b in &img.blocks {
        match b {
            Block::Program { addr, len } => code.push(format!("code {len} bytes at 0x{addr:08X}")),
            Block::Check { len } => code.push(format!("signature {len} bytes")),
            Block::End => {}
        }
    }
    l.push(format!("  Image: start \"{}\" for entity {}, {}, {} packets", img.magic, img.entity, code.join(", "), img.packets));
    let mut checks = vec!["SHA-256".to_string(), "whole signed image".to_string()];
    // problems with the image itself, as opposed to reasons not to update now
    let fit_start = blockers.len();
    match img.reset_inside {
        Some(true) => checks.push("reset vector inside the code".into()),
        Some(false) => blockers.push("the code's reset vector points outside it".into()),
        None => {}
    }
    match i.app_entity {
        Some(e) if e == img.entity => checks.push(format!("entity {e} is the running firmware")),
        Some(e) => blockers.push(format!("the image is for entity {}, the running firmware is entity {e}", img.entity)),
        // in update mode the device checks the entity itself
        None if boot_mode => checks.push(format!("entity {} (the device in update mode doesn't list it)", img.entity)),
        None => blockers.push("the device doesn't say which entity is its firmware".into()),
    }
    // "MPM 22.02.B0015" belongs with "MPM22_…"
    let family: String = t.firmware.split(['.']).next().unwrap_or("").replace(' ', "");
    let own_id = format!("{:04X}:{:04X}", t.vid, t.pid);
    if !family.is_empty() && img.magic.starts_with(&family) {
        checks.push(format!("{family} matches the {} firmware", if boot_mode { "device's" } else { "running" }));
    } else if boot_mode && p.bootloader_id(&i.models) == Some(own_id.as_str()) {
        // in update mode the device may not say which firmware it had; the
        // package naming this very bootloader is the product match
        checks.push(format!("the package names this bootloader ({own_id})"));
    } else {
        blockers.push(format!("the image is tagged {}, the device runs {fw}", img.magic));
    }
    let fit_end = blockers.len();
    l.push(format!("  Checked: {}", checks.join(", ")));
    let newer = crate::updates::newer(&p.version, t.firmware);
    let older = crate::updates::newer(t.firmware, &p.version);
    if t.firmware.is_empty() {
        l.push(format!("  Version: {}", p.version));
    } else {
        l.push(format!(
            "  Version: {} {} {}",
            p.version,
            if newer { "is newer than" } else if older { "is older than" } else { "is the same as" },
            t.firmware
        ));
    }
    // a device waiting in update mode takes the newest package there is
    if older && !boot_mode {
        blockers.push("the package is older than what the device runs".into());
    }
    let cable = p.usb_only && !p.updatable(t.vid, t.pid);
    if cable {
        let cable = p.ids.iter().find(|(_, up, force)| *up && !*force).map(|(id, _, _)| id.clone()).unwrap_or_default();
        blockers.push(format!("the package only updates over the USB cable ({cable}); the device is on {:04X}:{:04X} now", t.vid, t.pid));
    }
    let boot = p.bootloader_id(&i.models).unwrap_or("its bootloader ID");
    let ctrl = match i.dfu {
        Dfu::Control { feature, .. } => feature_label(feature),
        _ => "DfuControl".into(),
    };
    l.push("  The update would:".into());
    if i.dfu != Dfu::Bootloader {
        l.push(format!("    1. {ctrl} function 1 [01 00 00 00 'D' 'F' 'U']: the device restarts into its bootloader ({boot})"));
    }
    l.push(format!("    2. Dfu (0x00D0) function 4 with the start packet (\"{}\", entity {})", img.magic, img.entity));
    l.push(format!("    3. {} more packets through Dfu functions 1, 2, 3, 0, …, each acknowledged before the next", img.packets - 1));
    l.push("    4. The device checks Logitech's signature and answers \"DFU success\"; a wrong or damaged image is refused here".into());
    l.push(format!("    5. Dfu function 5 (restart, entity {}): it comes back running {}", img.entity, p.version));
    let reinstall = blockers.is_empty();
    let ready = reinstall && (newer || boot_mode);
    if !blockers.is_empty() {
        l.push(format!("  Not now: {}", blockers.join("; ")));
    } else if !ready {
        l.push("  Nothing to do: it's the same version (stipple --flash --reinstall writes it anyway).".into());
    }
    l.push("  Nothing was sent.".into());
    let summary = if let Some(m) = blockers[fit_start..fit_end].first() {
        format!("Logitech's {} package doesn't fit this device: {m}.", p.version)
    } else if ready && boot_mode {
        format!("The device waits in update mode. Logitech's {} package fits it: checksum, signed image, the right firmware part and product.", p.version)
    } else {
        let v = if newer {
            "It's newer than the device's firmware."
        } else if older {
            "It's older than the device's firmware."
        } else {
            "Same version as the device."
        };
        let mode = if matches!(i.dfu, Dfu::Control { ready: false, .. }) { " The device says update mode isn't available right now." } else { "" };
        let cable = if cable { " It updates only over the USB cable; plug the cable in to update." } else { "" };
        format!("Logitech's {} package checks out for this device: checksum, signed image, the right firmware part and product line. {v}{mode}{cable}", p.version)
    };
    Plan { summary, lines: l, newer, version: Some(p.version.clone()), ready, reinstall, package: Some(p.clone()) }
}

// ---------- flashing: the only part that writes ----------

/// What a status byte in a Dfu reply means, as fwupd reads it: Ok(true)
/// done, Ok(false) busy (the answer follows as an event), Err the device
/// refused.
fn dfu_status(s: u8) -> Result<bool, String> {
    Err(match s & 0x7F {
        0x01 | 0x02 | 0x05 | 0x06 => return Ok(true),
        0x03 | 0x19 | 0x23 => return Ok(false),
        0x11 => "the device's voltage is too low".into(),
        0x12 | 0x14 | 0x21 => "the device doesn't take this firmware".into(),
        0x13 => "unsupported encryption".into(),
        0x15 => "erasing the flash failed".into(),
        0x16 => "update mode wasn't started".into(),
        0x17 => "a packet arrived out of order".into(),
        0x18 => "unsupported command".into(),
        0x1A => "address out of range".into(),
        0x1B => "unaligned address".into(),
        0x1C => "bad size".into(),
        0x1D => "program data missing".into(),
        0x1E => "check data missing".into(),
        0x1F => "writing the flash failed".into(),
        0x20 => "the flash didn't verify".into(),
        0x22 => "the firmware check (Logitech's signature) failed".into(),
        0x04 | 0x10 => "the device reported an error".into(),
        s => format!("the device answered 0x{s:02X}"),
    })
}

/// Opens the first device on its cable (HID++ index 0xFF) whose product ID is
/// in `pids` and that `want` accepts.
fn open_wired(api: &mut hidapi::HidApi, vid: u16, pids: &[u16], want: &mut dyn FnMut(&mut Hidpp) -> bool) -> Option<(u16, Hidpp)> {
    for d in crate::hid::enumerate(api).into_iter().filter(|d| d.vid == vid && pids.contains(&d.pid)) {
        let Some((w, reads)) = crate::probe::hidpp_paths(&d) else { continue };
        let Some(link) = crate::hid::Link::open(api, &w, &reads, None) else { continue };
        let mut h = Hidpp::new(link, 0xFF);
        if matches!(h.ping(), Ok((major, _)) if major >= 2) && want(&mut h) {
            return Some((d.pid, h));
        }
    }
    None
}

/// Waits for the device to show up again after a restart: in update mode
/// (`boot`) or running its firmware.
fn wait_for(api: &mut hidapi::HidApi, vid: u16, pids: &[u16], boot: bool, t: Duration) -> Option<(u16, Hidpp)> {
    let end = Instant::now() + t;
    // the old one goes away first
    std::thread::sleep(Duration::from_millis(1500));
    while Instant::now() < end {
        if let Some(found) = open_wired(api, vid, pids, &mut |h| h.has(feat::DFU) == boot) {
            return Some(found);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    None
}

/// One packet through Dfu: written, then acknowledged (or refused).
fn send_packet(h: &Hidpp, dfu: u8, cmd: u8, pkt: &[u8]) -> Result<(), String> {
    let mut msg = [0u8; 20];
    msg[0] = LONG;
    msg[1] = h.idx;
    msg[2] = dfu;
    msg[3] = (cmd << 4) | SW_ID;
    msg[4..20].copy_from_slice(pkt);
    if !h.link.write(&msg) {
        return Err("the device stopped taking data".into());
    }
    let (idx, fs) = (h.idx, msg[3]);
    let report = |r: &[u8]| r.len() >= 9 && matches!(r[0], 0x10..=0x12) && r[1] == idx;
    let r = h
        .link
        .wait(Duration::from_secs(10), |r| report(r) && ((r[2] == dfu && r[3] == fs) || (r[2] == 0xFF && r[3] == dfu && r[4] == fs)))
        .ok_or("no answer within 10 seconds")?;
    if r[2] == 0xFF {
        return Err(format!("HID++ error {}", r[5]));
    }
    // status in byte 4 of the reply; while busy, the result comes later as
    // an event from the same feature
    let mut st = r[8];
    for _ in 0..10 {
        if dfu_status(st)? {
            return Ok(());
        }
        st = h.link.wait(Duration::from_secs(15), |r| report(r) && r[2] == dfu).ok_or("no answer within 15 seconds")?[8];
    }
    Err("the device stayed busy".into())
}

/// Writes `p` to the Logitech device on its cable with product ID `pid`. The
/// device restarts into its bootloader (unless it waits there already), takes
/// the image packet by packet, checks Logitech's signature and restarts into
/// the new firmware. `say` gets progress as text and percent. Returns the
/// firmware the device runs afterwards.
///
/// The caller has checked `p` against the device with `plan`; the device is
/// checked again here before anything is written. Nothing else may talk to
/// the device meanwhile (Stipple's own drivers let go of it first).
pub fn flash(vid: u16, pid: u16, p: &Package, say: &dyn Fn(&str, u32)) -> Result<String, String> {
    const UNCHANGED: &str = "Nothing was changed.";
    if crate::winsys::process_running(&crate::winsys::GHUB) {
        return Err(format!("G HUB is running and would talk to the device during the update; quit it first. {UNCHANGED}"));
    }
    if p.data.len() != p.image.packets * 16 {
        return Err(format!("The image isn't the one that was checked. {UNCHANGED}"));
    }
    // every product ID the device may come back under
    let pids: Vec<u16> = p
        .ids
        .iter()
        .filter_map(|(id, _, _)| {
            let (v, d) = id.split_once(':')?;
            (u16::from_str_radix(v, 16).ok()? == vid).then(|| u16::from_str_radix(d, 16).ok()).flatten()
        })
        .collect();
    #[allow(deprecated)]
    let mut api = hidapi::HidApi::new_without_enumerate().map_err(|e| format!("{e}. {UNCHANGED}"))?;

    say("Checking the device…", 0);
    let (_, mut h) = open_wired(&mut api, vid, &[pid], &mut |_| true).ok_or(format!("The device doesn't answer on its USB cable. {UNCHANGED}"))?;
    let info = h.fw_info().map_err(|e| format!("The device didn't say what it runs ({e:?}). {UNCHANGED}"))?;
    if let Some(e) = info.app_entity.filter(|&e| e != p.image.entity) {
        return Err(format!("The image is for firmware entity {}, the device's is {e}. {UNCHANGED}", p.image.entity));
    }
    let (_, mut h) = match info.dfu {
        Dfu::Bootloader => (pid, h),
        Dfu::Control { feature: feat::DFU_CONTROL_SIGNED, ready: true } => {
            say("Restarting the device into update mode…", 0);
            let fi = h.feature(feat::DFU_CONTROL_SIGNED).unwrap_or(0);
            if fi == 0 {
                return Err(format!("The device lost its update mode feature. {UNCHANGED}"));
            }
            crate::trace!("dfu: {:04X}:{pid:04X} setDfuControl enterDfu", vid);
            match h.request_t(fi, 1, &[1, 0, 0, 0, b'D', b'F', b'U'], Duration::from_secs(5)) {
                // it may restart before it answers
                Ok(_) | Err(crate::hidpp::Error::Timeout) | Err(crate::hidpp::Error::Io) => {}
                Err(e) => return Err(format!("The device refused update mode ({e:?}). {UNCHANGED}")),
            }
            drop(h);
            say("Waiting for the device in update mode…", 0);
            wait_for(&mut api, vid, &pids, true, Duration::from_secs(30)).ok_or(
                "The device didn't show up in update mode within 30 seconds. Its firmware hasn't been touched: unplug the cable, plug it back in and try again.",
            )?
        }
        _ => return Err(format!("Stipple can't put this device into update mode. {UNCHANGED}")),
    };

    // in update mode: one more look before the first write
    let dfu = h.feature(feat::DFU).unwrap_or(0);
    if dfu == 0 {
        return Err("The device is in update mode but has no Dfu feature. Nothing was written; unplug the cable and plug it back in.".into());
    }
    if let Some(e) = h.fw_info().ok().and_then(|i| i.app_entity).filter(|&e| e != p.image.entity) {
        return Err(format!(
            "In update mode the device lists firmware entity {e}, the image is for {}. Nothing was written; unplug the cable and plug it back in.",
            p.image.entity
        ));
    }
    h.link.flush();
    let n = p.image.packets;
    crate::trace!("dfu: writing {} ({n} packets) through Dfu at index {dfu}", p.file);
    let mut cmd = 4u8; // dfuStart, then 1, 2, 3, 0, 1, …
    let mut shown = u32::MAX;
    for k in 0..n {
        if let Err(e) = send_packet(&h, dfu, cmd, &p.data[k * 16..k * 16 + 16]) {
            crate::trace!("dfu: packet {} of {n}: {e}", k + 1);
            return Err(format!(
                "The update stopped at packet {} of {n}: {e}. The device stays in update mode, so the update can simply be run again.",
                k + 1
            ));
        }
        cmd = (cmd + 1) % 4;
        let pct = ((k + 1) * 100 / n) as u32;
        if pct != shown {
            shown = pct;
            say(&format!("Writing the firmware… {pct} %"), pct);
        }
    }
    crate::trace!("dfu: all {n} packets accepted, restarting entity {}", p.image.entity);

    say("Restarting the device…", 100);
    let _ = h.request_t(dfu, 5, &[p.image.entity], Duration::from_secs(5));
    drop(h);
    let (_, mut back) = wait_for(&mut api, vid, &pids, false, Duration::from_secs(30))
        .ok_or("The device took the new firmware. It hasn't come back yet; if it doesn't, unplug the cable and plug it back in.")?;
    let running = back.fw_info().ok().and_then(|i| i.app_entity).and_then(|e| back.firmware().ok()?.into_iter().nth(e as usize)).map(|f| f.1).unwrap_or_default();
    crate::trace!("dfu: back, running {running}");
    Ok(running)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small image laid out like Logitech's: start, code, signature, end.
    fn image(code_len: u32, reset: u32) -> Vec<u8> {
        let mut b = vec![0u8; 16];
        b[0] = 1;
        b[1] = 1;
        b[2..10].copy_from_slice(b"MPM22_D0");
        let header = |t: u8, addr: u32, len: u32| {
            let mut h = vec![0u8; 16];
            h[0] = t;
            h[1..5].copy_from_slice(&addr.to_be_bytes());
            h[5..9].copy_from_slice(&len.to_be_bytes());
            h
        };
        b.extend(header(1, 0x26000, code_len));
        let mut code = vec![0u8; code_len.div_ceil(16) as usize * 16];
        code[0..4].copy_from_slice(&0x2004_0000u32.to_le_bytes());
        code[4..8].copy_from_slice(&reset.to_le_bytes());
        b.extend(code);
        b.extend(header(2, 0, 256));
        b.extend(vec![0xA5u8; 256]);
        b.extend(header(3, 0, 0));
        b
    }

    #[test]
    fn whole_image() {
        let img = parse_image(&image(64, 0x26011)).unwrap();
        assert_eq!(img.entity, 1);
        assert_eq!(img.magic, "MPM22_D0");
        assert_eq!(img.blocks, vec![Block::Program { addr: 0x26000, len: 64 }, Block::Check { len: 256 }, Block::End]);
        assert_eq!(img.packets, 1 + 1 + 4 + 1 + 16 + 1);
        assert_eq!(img.reset_inside, Some(true));
    }

    #[test]
    fn reset_vector_outside() {
        assert_eq!(parse_image(&image(64, 0x90001)).unwrap().reset_inside, Some(false));
    }

    #[test]
    fn damaged_images_are_refused() {
        let good = image(64, 0x26011);
        // cut off: no end packet
        assert!(parse_image(&good[..good.len() - 16]).is_err());
        // not whole packets
        assert!(parse_image(&good[..good.len() - 3]).is_err());
        // something after the end packet
        let mut extra = good.clone();
        extra.extend([0u8; 16]);
        assert!(parse_image(&extra).is_err());
        // a block longer than the file
        let mut long = good.clone();
        long[16 + 5..16 + 9].copy_from_slice(&0x10_0000u32.to_be_bytes());
        assert!(parse_image(&long).is_err());
        // unknown block type
        let mut odd = good.clone();
        odd[16] = 0x07;
        assert!(parse_image(&odd).is_err());
        // no product tag
        let mut blank = good.clone();
        blank[2..12].fill(0);
        assert!(parse_image(&blank).is_err());
    }

    #[test]
    fn unsigned_image_is_refused() {
        let good = image(64, 0x26011);
        // drop the check block (16 header + 256 bytes) before the end packet
        let end = good.len() - 16;
        let mut unsigned = good[..end - 272].to_vec();
        unsigned.extend(&good[end..]);
        assert!(parse_image(&unsigned).unwrap_err().contains("isn't signed"));
    }

    fn package(entity: u8, magic: &[u8; 8], version: &str) -> Package {
        let mut b = image(64, 0x26011);
        b[0] = entity;
        b[2..10].copy_from_slice(magic);
        Package {
            source: Source::File(PathBuf::from("test")),
            version: version.into(),
            ids: vec![("046D:C090".into(), true, false), ("046D:4086".into(), false, false), ("046D:AAF6".into(), true, true)],
            usb_only: true,
            file: "test.dfu".into(),
            size: b.len(),
            sha256: String::new(),
            image: parse_image(&b).unwrap(),
            data: b.clone(),
        }
    }

    fn info() -> FwInfo {
        FwInfo { bootloader: "BL1 05.02.B0015".into(), app_entity: Some(1), models: vec![0x4086, 0xC090], dfu: Dfu::Control { feature: 0x00C2, ready: true } }
    }

    #[test]
    fn plan_checks_the_device() {
        let i = info();
        let wireless = Target { name: "G703", vid: 0x046D, pid: 0x4086, firmware: "MPM 22.02.B0015", info: &i };
        let cable = Target { pid: 0xC090, ..wireless };
        // same version, on the receiver: fits, nothing to do, cable needed
        let p = plan_with(&wireless, &[package(1, b"MPM22_D0", "22.02.15")], &[]);
        assert!(p.summary.contains("checks out") && p.summary.contains("Same version") && p.summary.contains("USB cable"), "{}", p.summary);
        assert!(!p.newer);
        // newer, on the cable
        let p = plan_with(&cable, &[package(1, b"MPM22_D0", "22.03.01")], &[]);
        assert!(p.newer && !p.summary.contains("USB cable"), "{}", p.summary);
        assert_eq!(p.lines.iter().filter(|l| l.contains("Not now")).count(), 0);
        // the bootloader's entity, or another product line: doesn't fit
        assert!(plan_with(&cable, &[package(0, b"MPM22_D0", "22.03.01")], &[]).summary.contains("doesn't fit"));
        assert!(plan_with(&cable, &[package(1, b"MPM23_D0", "23.00.01")], &[]).summary.contains("doesn't fit"));
        assert!(plan_with(&cable, &[package(1, b"RQR22_D0", "22.03.01")], &[]).summary.contains("doesn't fit"));
        // every plan ends saying nothing was sent
        assert_eq!(p.lines.last().map(|s| s.trim()), Some("Nothing was sent."));
    }

    #[test]
    fn plan_says_when_it_can_write() {
        let i = info();
        let wireless = Target { name: "G703", vid: 0x046D, pid: 0x4086, firmware: "MPM 22.02.B0015", info: &i };
        let cable = Target { pid: 0xC090, ..wireless };
        // newer, on the cable: ready, and the plan carries the package
        let p = plan_with(&cable, &[package(1, b"MPM22_D0", "22.03.01")], &[]);
        assert!(p.ready && p.reinstall && p.package.as_ref().is_some_and(|k| k.version == "22.03.01"));
        // newer, on the receiver: not now
        let p = plan_with(&wireless, &[package(1, b"MPM22_D0", "22.03.01")], &[]);
        assert!(!p.ready && !p.reinstall && p.summary.contains("plug the cable in"), "{}", p.summary);
        // same version on the cable: only a reinstall
        let p = plan_with(&cable, &[package(1, b"MPM22_D0", "22.02.15")], &[]);
        assert!(!p.ready && p.reinstall);
        assert!(p.lines.iter().any(|l| l.contains("--reinstall")));
        // older: neither
        let p = plan_with(&cable, &[package(1, b"MPM22_D0", "22.01.01")], &[]);
        assert!(!p.ready && !p.reinstall);
        // doesn't fit: neither
        let p = plan_with(&cable, &[package(1, b"MPM23_D0", "23.00.01")], &[]);
        assert!(!p.ready && !p.reinstall);
        // update mode not available, or entered through a feature Stipple doesn't drive
        let busy = FwInfo { dfu: Dfu::Control { feature: 0x00C2, ready: false }, ..info() };
        assert!(!plan_with(&Target { info: &busy, ..cable }, &[package(1, b"MPM22_D0", "22.03.01")], &[]).ready);
        let unsigned = FwInfo { dfu: Dfu::Control { feature: 0x00C1, ready: true }, ..info() };
        let p = plan_with(&Target { info: &unsigned, ..cable }, &[package(1, b"MPM22_D0", "22.03.01")], &[]);
        assert!(!p.ready && p.lines.iter().any(|l| l.contains("doesn't drive yet")));
    }

    /// A device left in update mode (product ID AAF6) takes the package that
    /// names its bootloader, whatever version it last had.
    #[test]
    fn device_in_update_mode_can_be_finished() {
        let boot = FwInfo { bootloader: "BL1 05.02.B0015".into(), app_entity: Some(1), models: vec![0x4086, 0xC090], dfu: Dfu::Bootloader };
        let t = Target { name: "G703", vid: 0x046D, pid: 0xAAF6, firmware: "", info: &boot };
        let p = plan_with(&t, &[package(1, b"MPM22_D0", "22.02.15")], &[]);
        assert!(p.ready, "{:?}", p.lines);
        assert!(p.summary.contains("waits in update mode"), "{}", p.summary);
        assert!(!p.lines.iter().any(|l| l.contains("1. ")), "no restart into update mode: it's there");
        // the wrong entity, or a bootloader the package doesn't name: no
        assert!(!plan_with(&t, &[package(0, b"MPM22_D0", "22.02.15")], &[]).ready);
        let other = Target { pid: 0xAAF7, ..t };
        assert!(!plan_with(&other, &[package(1, b"MPM22_D0", "22.02.15")], &[]).ready);
        // nothing listed as firmware in update mode: the device checks the entity itself
        let bare = FwInfo { app_entity: None, ..boot.clone() };
        assert!(plan_with(&Target { info: &bare, ..t }, &[package(1, b"MPM22_D0", "22.02.15")], &[]).ready);
    }

    #[test]
    fn dfu_status_codes() {
        for ok in [0x01, 0x02, 0x05, 0x06, 0x81] {
            assert_eq!(dfu_status(ok), Ok(true), "{ok:02X}");
        }
        for busy in [0x03, 0x19, 0x23] {
            assert_eq!(dfu_status(busy), Ok(false), "{busy:02X}");
        }
        assert!(dfu_status(0x22).unwrap_err().contains("signature"));
        assert!(dfu_status(0x11).unwrap_err().contains("voltage"));
        assert!(dfu_status(0x00).is_err());
        assert!(dfu_status(0x7E).unwrap_err().contains("0x7E"));
    }

    #[test]
    fn bootloader_id_is_the_forced_one() {
        assert_eq!(package(1, b"MPM22_D0", "22.02.15").bootloader_id(&[0x4086, 0xC090]), Some("046D:AAF6"));
    }

    /// G HUB's own G703 package, where this PC has it.
    #[test]
    fn ghub_package_if_present() {
        let (pkgs, problems) = find(0x046D, &[0x4086, 0xC090]);
        assert!(problems.is_empty(), "{problems:?}");
        if let Some(p) = pkgs.first() {
            assert_eq!(p.image.entity, 1);
            assert!(p.image.magic.starts_with("MPM22"));
            assert_eq!(p.image.reset_inside, Some(true));
            assert_eq!(p.image.check_bytes(), 256);
            assert_eq!(p.image.program_bytes() as usize + 256 + 16 * 4, p.size);
        }
    }

    /// A .depot laid out like Logitech's.
    fn depot(files: &[(&str, &[u8])]) -> Vec<u8> {
        let names: Vec<String> = files.iter().map(|(n, _)| format!("{{\"name\":\"{n}\",\"mode\":33206}}")).collect();
        let head = format!("{{\"files\":[{}]}}", names.join(","));
        let mut b = vec![0x10, 0x01, 0x17, 0x20];
        b.extend((head.len() as u32).to_le_bytes());
        b.extend(head.as_bytes());
        for (_, data) in files {
            b.extend((data.len() as u32).to_le_bytes());
            b.extend(*data);
        }
        b
    }

    /// The files of a small G703-style package: (dfu.json, manifest.json, image).
    fn package_files(hash_of: &[u8]) -> (String, String, Vec<u8>) {
        let img = image(64, 0x26011);
        let hash: String = crate::updates::sha256(hash_of).iter().map(|x| format!("{x:02X}")).collect();
        let dfu = format!(
            r#"{{"contents":[{{"interfaceInfos":[{{"interfaceId":"046d_c090","updatable":true}},{{"interfaceId":"046d_4086"}},{{"interfaceId":"046d_aaf6","updatable":true,"force":true}}],"version":"22.02.15","binaryFileKey":{{"key":"dfu_binary","hash":"{hash}"}}}}],"startBlockers":["BLOCKER_CONNECT_USB"]}}"#
        );
        let manifest = r#"{"resources":[{"key":"dfu_binary","src":"fw.dfu"}],"releaseNotes":[]}"#.to_string();
        (dfu, manifest, img)
    }

    #[test]
    fn depot_package() {
        let img = image(64, 0x26011);
        let (dfu, manifest, img) = package_files(&img);
        let b = depot(&[("manifest.json", manifest.as_bytes()), ("dfu.json", dfu.as_bytes()), ("fw.dfu", &img), ("release_notes/en-US.html", b"<p>notes</p>")]);
        let files = read_depot(&b).unwrap();
        assert_eq!(files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["manifest.json", "dfu.json", "fw.dfu", "release_notes/en-US.html"]);
        let pkgs = load_depot(&b, Source::File("t.depot".into())).unwrap();
        assert_eq!(pkgs.len(), 1);
        let p = &pkgs[0];
        assert_eq!(p.version, "22.02.15");
        assert_eq!(p.file, "fw.dfu");
        assert!(p.usb_only && p.updatable(0x046D, 0xC090) && !p.updatable(0x046D, 0x4086));
        assert_eq!(p.bootloader_id(&[0x4086, 0xC090]), Some("046D:AAF6"));
        assert_eq!(p.image.magic, "MPM22_D0");
    }

    #[test]
    fn damaged_depots_are_refused() {
        let img = image(64, 0x26011);
        let (dfu, manifest, img) = package_files(&img);
        let good = depot(&[("manifest.json", manifest.as_bytes()), ("dfu.json", dfu.as_bytes()), ("fw.dfu", &img)]);
        assert!(load_depot(&good, Source::File("t".into())).is_ok());
        // another file type
        let mut magic = good.clone();
        magic[0] = 0x50;
        assert!(read_depot(&magic).unwrap_err().contains("not a Logitech"));
        // cut short, or something after the last file
        assert!(read_depot(&good[..good.len() - 1]).is_err());
        let mut extra = good.clone();
        extra.push(0);
        assert!(read_depot(&extra).unwrap_err().contains("follow the last file"));
        // a header length past the end
        let mut head = good.clone();
        head[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_depot(&head).is_err());
        // a file length past the end
        let mut long = good.clone();
        let at = 8 + u32::from_le_bytes([good[4], good[5], good[6], good[7]]) as usize;
        long[at..at + 4].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
        assert!(read_depot(&long).is_err());
        // names that would leave the package, or come twice
        assert!(read_depot(&depot(&[("../dfu.json", b"x")])).unwrap_err().contains("odd file name"));
        assert!(read_depot(&depot(&[("C:/x", b"x")])).is_err());
        assert!(read_depot(&depot(&[("/x", b"x")])).is_err());
        assert!(read_depot(&depot(&[("a", b"x"), ("a", b"y")])).unwrap_err().contains("twice"));
        // no files at all
        assert!(read_depot(&depot(&[])).is_err());
        // a package without its image
        let no_image = depot(&[("manifest.json", manifest.as_bytes()), ("dfu.json", dfu.as_bytes())]);
        assert!(load_depot(&no_image, Source::File("t".into())).unwrap_err().contains("no fw.dfu"));
    }

    #[test]
    fn depot_image_must_match_its_checksum() {
        let (dfu, manifest, img) = package_files(b"another file");
        let b = depot(&[("manifest.json", manifest.as_bytes()), ("dfu.json", dfu.as_bytes()), ("fw.dfu", &img)]);
        assert!(load_depot(&b, Source::File("t".into())).unwrap_err().contains("SHA-256"));
    }

    /// Logitech's G703 .depot (STIPPLE_TEST_DEPOT names the file) holds
    /// exactly what G HUB unpacked from it, where this PC has G HUB's copy.
    #[test]
    fn logitech_depot_if_present() {
        let Some(path) = std::env::var_os("STIPPLE_TEST_DEPOT").map(PathBuf::from) else { return };
        let b = std::fs::read(&path).unwrap();
        let files = read_depot(&b).unwrap();
        let pkgs = load_depot(&b, Source::File(path.clone())).unwrap();
        let p = &pkgs[0];
        assert!(p.has(0x046D, 0xC090) && p.has(0x046D, 0x4086));
        assert_eq!(p.image.entity, 1);
        assert!(p.image.magic.starts_with("MPM22"));
        assert_eq!(p.image.reset_inside, Some(true));
        // the same package as G HUB's, file for file
        let dirs = std::fs::read_dir(ghub_depots()).into_iter().flatten().flatten().flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten().map(|i| i.path()));
        let ghub = dirs.filter(|d| d.join("dfu.json").is_file()).find(|d| load(d).is_ok_and(|g| g.iter().any(|g| g.sha256 == p.sha256)));
        if let Some(dir) = ghub {
            for (name, data) in &files {
                assert_eq!(std::fs::read(dir.join(name)).unwrap(), *data, "{name}");
            }
            eprintln!("{} files match {}", files.len(), dir.display());
        }
    }
}
