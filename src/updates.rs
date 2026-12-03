//! Update checks. One small TOML manifest lists the latest app release, newer
//! device descriptors ("drivers") and a firmware catalog: per device (or per
//! maker) the latest version and how it's flashed. Drivers install in place
//! after a SHA-256 check. A maker's firmware updater is downloaded, checked
//! (size, SHA-256 and Authenticode signer) and started; web updaters and
//! download pages open in the browser. HTTPS goes through WinHTTP, hashing
//! through BCrypt and signatures through WinVerifyTrust, so none of it adds
//! code to the binary.

use crate::descriptor;
use crate::winsys::wide;
use serde::Deserialize;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Networking::WinHttp::*;

/// The official update list, published from the repository.
pub const DEFAULT_URL: &str = "https://raw.githubusercontent.com/Yassan01/stipple/main/updates/stipple.toml";

/// The configured update source, or the official list when none is set.
pub fn source(url: &str) -> &str {
    let u = url.trim();
    if u.is_empty() {
        DEFAULT_URL
    } else {
        u
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AppRelease {
    pub version: String,
    pub url: String,
    pub notes: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Driver {
    pub id: String,
    pub name: String,
    pub version: u32,
    /// VID:PID list, so a brand-new device file is only offered for hardware
    /// that is actually plugged in
    #[serde(rename = "match")]
    pub matches: Vec<String>,
    pub url: String,
    pub sha256: String,
    pub notes: String,
}

/// One catalog entry: where a device's firmware comes from.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Firmware {
    /// "VID:PID", or "VID:*" for everything from one maker; one or a list
    #[serde(rename = "match", deserialize_with = "one_or_many")]
    pub matches: Vec<String>,
    pub name: String,
    /// The latest version, compared number by number with what the device
    /// reports. Empty when the updater finds out by itself.
    pub version: String,
    /// "tool", "web", "app" or "page"; see `Method`
    pub method: String,
    pub url: String,
    pub notes: String,
    /// tool: the updater file's SHA-256 and size, and who signs it
    pub sha256: String,
    pub size: u64,
    pub signer: String,
    /// tool: command-line arguments for the updater
    pub args: Vec<String>,
    /// Logitech: the firmware package on Logitech's update server (the
    /// .depot G HUB downloads), pinned by its SHA-256 and size
    pub package: Option<FwPackage>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct FwPackage {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Method {
    /// the maker's updater for Windows: downloaded, checked and started
    Tool,
    /// an updater page that runs in Chrome or Edge (WebHID)
    Web,
    /// only through the maker's own app (G HUB and the like)
    App,
    /// a download page
    Page,
}

impl Firmware {
    pub fn method(&self) -> Method {
        match self.method.trim() {
            "tool" => Method::Tool,
            "web" => Method::Web,
            "app" => Method::App,
            _ => Method::Page,
        }
    }
    /// 2 for an exact VID:PID match, 1 for a whole maker ("VID:*").
    pub fn score(&self, vid_pid: &str) -> u8 {
        let mut best = 0;
        for m in &self.matches {
            let m = m.trim();
            if m.eq_ignore_ascii_case(vid_pid) {
                return 2;
            }
            if let Some(vid) = m.strip_suffix(":*") {
                if vid_pid.split(':').next().is_some_and(|v| v.eq_ignore_ascii_case(vid)) {
                    best = 1;
                }
            }
        }
        best
    }
    /// Vendor IDs this entry is for, so Stipple can let go of those devices
    /// while the maker's updater runs.
    pub fn vids(&self) -> Vec<u16> {
        self.matches.iter().filter_map(|m| u16::from_str_radix(m.trim().split(':').next()?, 16).ok()).collect()
    }
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum M {
        One(String),
        Many(Vec<String>),
    }
    Ok(match M::deserialize(d)? {
        M::One(s) => vec![s],
        M::Many(v) => v,
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub app: Option<AppRelease>,
    pub driver: Vec<Driver>,
    pub firmware: Vec<Firmware>,
}

/// What a check found.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub app: Option<AppRelease>,
    /// (driver, name shown to the user, installed version or 0 for new)
    pub drivers: Vec<(Driver, String, u32)>,
    /// the catalog entry for each connected device that has one
    pub firmware: Vec<FwFound>,
}

#[derive(Clone, Debug)]
pub struct FwFound {
    /// VID:PID of the device
    pub dev: String,
    pub name: String,
    /// what the device reports, or "" when it can't say
    pub cur: String,
    pub fw: Firmware,
    /// the catalog lists a newer version than the device runs
    pub newer: bool,
}

impl Found {
    pub fn count(&self) -> usize {
        self.app.is_some() as usize + self.drivers.len() + self.firmware.iter().filter(|f| f.newer).count()
    }
}

/// Numeric parts of a version string: "MPM 22.02.B0015" → [22, 2, 15].
pub fn version_parts(s: &str) -> Vec<u64> {
    let mut v = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            cur.push(c);
        } else if !cur.is_empty() {
            v.push(cur.parse().unwrap_or(0));
            cur.clear();
        }
    }
    if !cur.is_empty() {
        v.push(cur.parse().unwrap_or(0));
    }
    v
}

/// The word of a version string that holds the version: "MPM 22.02.B0015" →
/// "22.02.B0015", "U1 37.00.B0131" → "37.00.B0131" (not the 1 of "U1"),
/// "v1.0.0 2025-06-23" → "v1.0.0".
fn core(s: &str) -> &str {
    s.split_whitespace().find(|w| w.contains('.') && w.chars().any(|c| c.is_ascii_digit())).unwrap_or(s)
}

pub fn newer(latest: &str, current: &str) -> bool {
    let (a, b) = (version_parts(core(latest)), version_parts(core(current)));
    !a.is_empty() && !b.is_empty() && a > b
}

/// A USB device's own revision (bcdDevice), the one version every device
/// has: 0x0102 → "1.02". Many makers count their firmware in it.
pub fn usb_rev(bcd: u16) -> String {
    if bcd == 0 {
        String::new()
    } else {
        format!("{:X}.{:02X}", bcd >> 8, bcd & 0xFF)
    }
}

/// devices: every connected device as (VID:PID, name, firmware string or "")
pub fn check(url: &str, devices: &[(String, String, String)]) -> Result<Found, String> {
    let body = fetch(url)?;
    let text = String::from_utf8(body).map_err(|_| "The manifest isn't UTF-8 text".to_string())?;
    let m: Manifest = toml::from_str(&text).map_err(|e| format!("The manifest isn't valid: {}", e.message()))?;
    let mut f = Found::default();
    if let Some(a) = m.app {
        if newer(&a.version, env!("CARGO_PKG_VERSION")) {
            f.app = Some(a);
        }
    }
    let have = descriptor::all();
    for d in m.driver {
        let cur = have.iter().find(|h| h.id == d.id);
        let cur_v = cur.map(|h| h.version).unwrap_or(0);
        let plugged = d.matches.iter().any(|m| devices.iter().any(|(vp, _, _)| m.eq_ignore_ascii_case(vp)));
        if d.version > cur_v && (plugged || cur.is_some_and(|h| h.installed)) {
            let name = cur.and_then(|h| h.name.clone()).or_else(|| (!d.name.is_empty()).then(|| d.name.clone())).unwrap_or_else(|| d.id.clone());
            f.drivers.push((d, name, cur_v));
        }
    }
    // per device the closest entry: its own before its maker's
    for (vp, name, cur) in devices {
        if f.firmware.iter().any(|x| x.dev == *vp) {
            continue;
        }
        let mut best: Option<&Firmware> = None;
        for fw in &m.firmware {
            if fw.score(vp) > best.map(|b| b.score(vp)).unwrap_or(0) {
                best = Some(fw);
            }
        }
        if let Some(fw) = best {
            let newer = !fw.version.is_empty() && !cur.is_empty() && newer(&fw.version, cur);
            f.firmware.push(FwFound { dev: vp.clone(), name: name.clone(), cur: cur.clone(), fw: fw.clone(), newer });
        }
    }
    Ok(f)
}

/// Check a whole update list the way clients will see it: every device file
/// is downloaded and must match its checksum, id and version.
pub fn validate(url: &str) -> Result<Vec<String>, String> {
    let body = fetch(url)?;
    let text = String::from_utf8(body).map_err(|_| "The list isn't UTF-8 text".to_string())?;
    let m: Manifest = toml::from_str(&text).map_err(|e| format!("The list isn't valid: {}", e.message()))?;
    let mut out = Vec::new();
    if let Some(a) = &m.app {
        out.push(format!("app {} (this build is {}) {}", a.version, env!("CARGO_PKG_VERSION"), a.url));
    }
    for d in &m.driver {
        let r = fetch(&d.url).and_then(|b| {
            let got: String = sha256(&b).iter().map(|x| format!("{x:02x}")).collect();
            if got != d.sha256.trim().to_lowercase() {
                return Err(format!("checksum mismatch (file is {got})"));
            }
            let desc = String::from_utf8(b).ok().and_then(|t| descriptor::parse(&t)).ok_or("not a device file")?;
            if desc.id != d.id || desc.version != d.version {
                return Err(format!("file says {} v{}", desc.id, desc.version));
            }
            Ok(())
        });
        out.push(format!("driver {} v{}: {}", d.id, d.version, r.err().unwrap_or_else(|| "ok".into())));
    }
    for f in &m.firmware {
        let what = format!("firmware {} {} ({})", f.matches.join(" "), if f.version.is_empty() { "any version" } else { &f.version }, f.method);
        let r = match f.method() {
            Method::Tool => inspect_tool(f),
            _ if !f.url.starts_with("https://") => Err("needs an https:// url".into()),
            _ => Ok(f.url.clone()),
        };
        out.push(format!("{what}: {}", r.unwrap_or_else(|e| e)));
        if let Some(p) = &f.package {
            out.push(format!("  package {}: {}", p.url.trim(), inspect_package(f, p).unwrap_or_else(|e| e)));
        }
    }
    Ok(out)
}

/// Download, verify and install one device descriptor.
pub fn install(d: &Driver) -> Result<(), String> {
    let body = fetch(&d.url)?;
    let want = d.sha256.trim().to_lowercase();
    if want.len() != 64 {
        return Err("The manifest has no SHA-256 for this driver".into());
    }
    let got: String = sha256(&body).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err("Checksum mismatch, nothing was installed".into());
    }
    let text = String::from_utf8(body).map_err(|_| "Not a text file".to_string())?;
    let desc = descriptor::parse(&text).ok_or("Not a valid device descriptor")?;
    if desc.id != d.id || desc.version != d.version {
        return Err("The file doesn't match the manifest entry".into());
    }
    let dir = crate::config::devices_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe: String = desc.id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    std::fs::write(dir.join(format!("{safe}.toml")), text).map_err(|e| e.to_string())?;
    descriptor::reload();
    Ok(())
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let mut out = [0u8; 32];
    unsafe {
        BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32);
    }
    out
}

const MAX: usize = 2 * 1024 * 1024;
/// The largest updater Stipple downloads when the list gives no size.
const TOOL_MAX: u64 = 512 * 1024 * 1024;

/// A `file:///` address as a path (for trying a list before publishing it).
fn local(url: &str) -> Option<String> {
    url.trim().strip_prefix("file:///").map(|p| p.replace('/', "\\"))
}

/// GET over HTTPS (or read a local file, for testing a manifest).
pub fn fetch(url: &str) -> Result<Vec<u8>, String> {
    if let Some(p) = local(url) {
        return std::fs::read(&p).map_err(|e| format!("{p}: {e}"));
    }
    let mut out = Vec::new();
    get(url, &mut |b, _| {
        out.extend_from_slice(b);
        if out.len() > MAX {
            return Err("The download is too large".into());
        }
        Ok(())
    })?;
    Ok(out)
}

/// GET over HTTPS, handing the body to `sink` piece by piece along with the
/// size the server announced (0 when it didn't).
fn get(url: &str, sink: &mut dyn FnMut(&[u8], u64) -> Result<(), String>) -> Result<(), String> {
    let url = url.trim();
    if !url.starts_with("https://") {
        return Err("Only https:// addresses are allowed".into());
    }
    unsafe {
        let wurl = wide(url);
        let mut host = [0u16; 256];
        let mut path = [0u16; 2048];
        let mut uc: URL_COMPONENTS = std::mem::zeroed();
        uc.dwStructSize = std::mem::size_of::<URL_COMPONENTS>() as u32;
        uc.lpszHostName = host.as_mut_ptr();
        uc.dwHostNameLength = host.len() as u32;
        uc.lpszUrlPath = path.as_mut_ptr();
        uc.dwUrlPathLength = path.len() as u32;
        let mut extra = [0u16; 2048];
        uc.lpszExtraInfo = extra.as_mut_ptr();
        uc.dwExtraInfoLength = extra.len() as u32;
        if WinHttpCrackUrl(wurl.as_ptr(), 0, 0, &mut uc) == 0 {
            return Err("That address doesn't look right".into());
        }
        let mut full_path: Vec<u16> = path[..uc.dwUrlPathLength as usize].to_vec();
        full_path.extend_from_slice(&extra[..uc.dwExtraInfoLength as usize]);
        full_path.push(0);
        let agent = wide(concat!("Stipple/", env!("CARGO_PKG_VERSION")));
        let s = WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0);
        if s.is_null() {
            return Err("Networking isn't available".into());
        }
        WinHttpSetTimeouts(s, 5000, 5000, 10000, 15000);
        let c = WinHttpConnect(s, host.as_ptr(), uc.nPort, 0);
        let r = if c.is_null() { null_mut() } else { WinHttpOpenRequest(c, wide("GET").as_ptr(), full_path.as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE) };
        let close = |r: *mut c_void, c: *mut c_void| {
            if !r.is_null() {
                WinHttpCloseHandle(r);
            }
            if !c.is_null() {
                WinHttpCloseHandle(c);
            }
            WinHttpCloseHandle(s);
        };
        if r.is_null() || WinHttpSendRequest(r, null(), 0, null(), 0, 0, 0) == 0 || WinHttpReceiveResponse(r, null_mut()) == 0 {
            close(r, c);
            return Err("Couldn't reach the server".into());
        }
        let mut status: u32 = 0;
        let mut len = 4u32;
        WinHttpQueryHeaders(r, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), &mut status as *mut u32 as *mut c_void, &mut len, null_mut());
        if status != 200 {
            close(r, c);
            return Err(format!("The server answered {status}"));
        }
        let mut total: u32 = 0;
        let mut len = 4u32;
        WinHttpQueryHeaders(r, WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER, null(), &mut total as *mut u32 as *mut c_void, &mut len, null_mut());
        let mut buf = vec![0u8; 64 * 1024];
        let res = loop {
            let mut read = 0u32;
            if WinHttpReadData(r, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read) == 0 {
                break Err("The download broke off".to_string());
            }
            if read == 0 {
                break Ok(());
            }
            if let Err(e) = sink(&buf[..read as usize], total as u64) {
                break Err(e);
            }
        };
        close(r, c);
        res
    }
}

// ---- makers' firmware updaters ----

/// A checked updater, ready to start. The file stays open without write
/// sharing until this is dropped, so nothing can swap it between the check
/// and the start.
pub struct Tool {
    pub path: std::path::PathBuf,
    pub signer: String,
    _lock: std::fs::File,
}

fn tool_path(fw: &Firmware) -> std::path::PathBuf {
    let clean = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect::<String>();
    let last = clean(fw.url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or(""));
    let low = last.to_lowercase();
    let name = if last.len() > 4 && (low.ends_with(".exe") || low.ends_with(".msi")) {
        last
    } else {
        let n = clean(&fw.name.replace(' ', "-"));
        format!("{}-{}.exe", if n.is_empty() { "firmware-updater" } else { &n }, clean(&fw.version))
    };
    std::env::temp_dir().join("Stipple").join(name)
}

/// Downloads `url` to `dst` (through a .part file), reporting whole percents.
fn download(url: &str, dst: &std::path::Path, max: u64, progress: &dyn Fn(u32)) -> Result<(), String> {
    use std::io::Write;
    if let Some(dir) = dst.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let part = dst.with_extension("part");
    if let Some(p) = local(url) {
        std::fs::copy(&p, &part).map_err(|e| format!("{p}: {e}"))?;
    } else {
        let mut f = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let (mut got, mut shown) = (0u64, u32::MAX);
        let r = get(url, &mut |b, total| {
            got += b.len() as u64;
            if got > max {
                return Err("The download is larger than the update list says".into());
            }
            f.write_all(b).map_err(|e| e.to_string())?;
            let t = if total > 0 { total } else { max };
            let pct = (got * 100 / t.max(1)).min(100) as u32;
            if pct != shown {
                shown = pct;
                progress(pct);
            }
            Ok(())
        });
        drop(f);
        if let Err(e) = r {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    }
    let _ = std::fs::remove_file(dst);
    std::fs::rename(&part, dst).map_err(|e| e.to_string())
}

/// Opens a file so nobody can write it, and hashes it: (file, sha256 hex, size).
fn digest(path: &std::path::Path) -> Result<(std::fs::File, String, u64), String> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Security::Cryptography::*;
    const FILE_SHARE_READ: u32 = 1;
    let mut f = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).map_err(|e| e.to_string())?;
    let mut out = [0u8; 32];
    let mut n = 0u64;
    unsafe {
        let mut h: BCRYPT_HASH_HANDLE = null_mut();
        if BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, null_mut(), 0, null(), 0, 0) != 0 {
            return Err("Hashing isn't available".into());
        }
        let mut buf = vec![0u8; 1 << 20];
        let r = loop {
            match f.read(&mut buf) {
                Ok(0) => break Ok(()),
                Ok(k) => {
                    BCryptHashData(h, buf.as_ptr(), k as u32, 0);
                    n += k as u64;
                }
                Err(e) => break Err(e.to_string()),
            }
        };
        BCryptFinishHash(h, out.as_mut_ptr(), 32, 0);
        BCryptDestroyHash(h);
        r?;
    }
    Ok((f, out.iter().map(|b| format!("{b:02x}")).collect(), n))
}

/// Who signed a file (the Authenticode certificate's name), if Windows trusts
/// the signature.
pub fn signer(path: &std::path::Path) -> Result<String, String> {
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::Security::Cryptography::*;
    use windows_sys::Win32::Security::WinTrust::*;
    unsafe {
        let wpath = wide(&path.display().to_string());
        let mut fi: WINTRUST_FILE_INFO = zeroed();
        fi.cbStruct = size_of::<WINTRUST_FILE_INFO>() as u32;
        fi.pcwszFilePath = wpath.as_ptr();
        let mut wd: WINTRUST_DATA = zeroed();
        wd.cbStruct = size_of::<WINTRUST_DATA>() as u32;
        wd.dwUIChoice = WTD_UI_NONE;
        wd.fdwRevocationChecks = WTD_REVOKE_NONE;
        wd.dwUnionChoice = WTD_CHOICE_FILE;
        wd.Anonymous.pFile = &mut fi;
        wd.dwStateAction = WTD_STATEACTION_VERIFY;
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let r = WinVerifyTrust(null_mut(), &mut action, &mut wd as *mut WINTRUST_DATA as *mut c_void);
        let mut name = String::new();
        if r == 0 {
            let prov = WTHelperProvDataFromStateData(wd.hWVTStateData);
            let sg = if prov.is_null() { null_mut() } else { WTHelperGetProvSignerFromChain(prov, 0, 0, 0) };
            if !sg.is_null() && (*sg).csCertChain > 0 && !(*sg).pasCertChain.is_null() {
                let cert = (*(*sg).pasCertChain).pCert;
                let mut buf = [0u16; 256];
                let n = CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, null(), buf.as_mut_ptr(), buf.len() as u32);
                name = String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)]);
            }
        }
        wd.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(null_mut(), &mut action, &mut wd as *mut WINTRUST_DATA as *mut c_void);
        if r != 0 {
            return Err(format!("it has no signature Windows trusts (0x{:08X})", r as u32));
        }
        if name.is_empty() {
            return Err("its signer can't be read".into());
        }
        Ok(name)
    }
}

/// Checks a downloaded updater against its catalog entry.
fn check_tool(path: &std::path::Path, fw: &Firmware) -> Result<Tool, String> {
    let (lock, got, n) = digest(path)?;
    if fw.size > 0 && n != fw.size {
        return Err(format!("The updater is {n} bytes, the update list says {}. Nothing was started.", fw.size));
    }
    if got != fw.sha256.trim().to_lowercase() {
        return Err("The updater doesn't match the update list's checksum (the maker may have replaced it). Nothing was started.".into());
    }
    let who = signer(path).map_err(|e| format!("The updater can't be trusted: {e}. Nothing was started."))?;
    if !who.trim().eq_ignore_ascii_case(fw.signer.trim()) {
        return Err(format!("The updater is signed by {who}, not {}. Nothing was started.", fw.signer.trim()));
    }
    Ok(Tool { path: path.to_path_buf(), signer: who, _lock: lock })
}

/// Downloads a maker's firmware updater and checks size, SHA-256 and signer.
/// A copy from an earlier click is used again if it still checks out.
pub fn fetch_tool(fw: &Firmware, progress: &dyn Fn(u32)) -> Result<Tool, String> {
    if fw.sha256.trim().len() != 64 || fw.signer.trim().is_empty() {
        return Err("The update list has no checksum or signer for this updater".into());
    }
    let path = tool_path(fw);
    if path.exists() {
        if let Ok(t) = check_tool(&path, fw) {
            return Ok(t);
        }
    }
    download(&fw.url, &path, if fw.size > 0 { fw.size } else { TOOL_MAX }, progress)?;
    check_tool(&path, fw)
}

/// The largest firmware package Stipple downloads when the list gives no size.
const PACKAGE_MAX: u64 = 64 * 1024 * 1024;

/// Where Stipple keeps the firmware packages it downloaded, each named by its
/// SHA-256 (%LOCALAPPDATA%\Stipple\firmware).
pub fn package_dir() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Stipple").join("firmware")
}

/// The file a package is kept in once downloaded, or None when the list
/// doesn't pin its checksum.
pub fn package_path(p: &FwPackage) -> Option<std::path::PathBuf> {
    let want = p.sha256.trim().to_lowercase();
    (want.len() == 64 && want.chars().all(|c| c.is_ascii_hexdigit())).then(|| package_dir().join(format!("{want}.depot")))
}

/// Downloads a firmware package from the maker's update server, once. It
/// must have the size and SHA-256 the update list pins, or it's deleted.
pub fn fetch_package(p: &FwPackage, progress: &dyn Fn(u32)) -> Result<std::path::PathBuf, String> {
    let path = package_path(p).ok_or("The update list has no checksum for this package")?;
    if !p.url.trim().starts_with("https://") && local(&p.url).is_none() {
        return Err("The package's address isn't https://".into());
    }
    let want = p.sha256.trim().to_lowercase();
    if digest(&path).is_ok_and(|(_, got, _)| got == want) {
        return Ok(path);
    }
    download(p.url.trim(), &path, if p.size > 0 { p.size } else { PACKAGE_MAX }, progress)?;
    let (lock, got, n) = digest(&path)?;
    drop(lock);
    if got != want || (p.size > 0 && n != p.size) {
        let _ = std::fs::remove_file(&path);
        return Err("The package doesn't match the update list's checksum, so it was deleted.".into());
    }
    Ok(path)
}

/// For --check-updates: downloads a firmware package, reads it and checks it
/// against the entry, or says what to fill in. It isn't kept.
fn inspect_package(f: &Firmware, p: &FwPackage) -> Result<String, String> {
    if !p.url.trim().starts_with("https://") && local(&p.url).is_none() {
        return Err("needs an https:// url".into());
    }
    let tmp = std::env::temp_dir().join("Stipple").join("check-package.depot");
    let r = download(p.url.trim(), &tmp, if p.size > 0 { p.size } else { PACKAGE_MAX }, &|_| {}).and_then(|_| std::fs::read(&tmp).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&tmp);
    let b = r?;
    let got: String = sha256(&b).iter().map(|x| format!("{x:02x}")).collect();
    let pkgs = crate::dfu::load_depot(&b, crate::dfu::Source::File(p.url.trim().into()))?;
    let what: Vec<String> = pkgs.iter().map(|k| format!("{} for {}", k.version, k.ids.iter().map(|i| i.0.as_str()).collect::<Vec<_>>().join(" "))).collect();
    let what = what.join("; ");
    let version_ok = f.version.is_empty() || pkgs.iter().any(|k| version_parts(&k.version) == version_parts(&f.version));
    if !version_ok {
        return Err(format!("the package has firmware {what}, the entry says {}", f.version));
    }
    Ok(if got == p.sha256.trim().to_lowercase() && (p.size == 0 || p.size == b.len() as u64) {
        format!("ok, {} bytes, firmware {what}", b.len())
    } else {
        format!("fill in: sha256 = \"{got}\", size = {} (firmware {what})", b.len())
    })
}

/// For --check-updates: downloads an updater and checks it, or says what to
/// fill in when the entry has no checksum yet. Nothing is started.
fn inspect_tool(fw: &Firmware) -> Result<String, String> {
    let path = tool_path(fw);
    download(&fw.url, &path, if fw.size > 0 { fw.size } else { TOOL_MAX }, &|_| {})?;
    let (lock, got, n) = digest(&path)?;
    let who = signer(&path).unwrap_or_else(|e| format!("({e})"));
    drop(lock);
    let _ = std::fs::remove_file(&path);
    let ok = got == fw.sha256.trim().to_lowercase() && (fw.size == 0 || fw.size == n) && who.eq_ignore_ascii_case(fw.signer.trim());
    Ok(if ok {
        format!("ok, {n} bytes, signed by {who}")
    } else {
        format!("fill in: sha256 = \"{got}\", size = {n}, signer = \"{who}\"")
    })
}
