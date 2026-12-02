//! Update checks. One small TOML manifest lists the latest app release, newer
//! device descriptors ("drivers") and the latest firmware per device. Drivers
//! install in place after a SHA-256 check; app and firmware updates are
//! announced with a link. HTTPS goes through WinHTTP, hashing through
//! BCrypt, so neither adds code to the binary.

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

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Firmware {
    #[serde(rename = "match")]
    pub matches: String,
    pub version: String,
    pub url: String,
    pub notes: String,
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
    /// (device name, current firmware, latest)
    pub firmware: Vec<(String, String, Firmware)>,
}

impl Found {
    pub fn count(&self) -> usize {
        self.app.is_some() as usize + self.drivers.len() + self.firmware.len()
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

pub fn newer(latest: &str, current: &str) -> bool {
    let (a, b) = (version_parts(latest), version_parts(current));
    !a.is_empty() && !b.is_empty() && a > b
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
    for fw in m.firmware {
        for (vp, name, cur) in devices {
            if fw.matches.eq_ignore_ascii_case(vp) && !cur.is_empty() && newer(&fw.version, cur) {
                f.firmware.push((name.clone(), cur.clone(), fw.clone()));
            }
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
        out.push(format!("firmware {} {} {}", f.matches, f.version, f.url));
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

/// GET over HTTPS (or read a local file, for testing a manifest).
pub fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let url = url.trim();
    if let Some(p) = url.strip_prefix("file:///") {
        let p = p.replace('/', "\\");
        return std::fs::read(&p).map_err(|e| format!("{p}: {e}"));
    }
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
        WinHttpSetTimeouts(s, 5000, 5000, 10000, 10000);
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
            return Err("Couldn't reach the update server".into());
        }
        let mut status: u32 = 0;
        let mut len = 4u32;
        WinHttpQueryHeaders(r, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), &mut status as *mut u32 as *mut c_void, &mut len, null_mut());
        if status != 200 {
            close(r, c);
            return Err(format!("The server answered {status}"));
        }
        let mut out = Vec::new();
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(r, &mut avail) == 0 || avail == 0 {
                break;
            }
            let start = out.len();
            out.resize(start + avail as usize, 0);
            let mut read = 0u32;
            if WinHttpReadData(r, out[start..].as_mut_ptr() as *mut c_void, avail, &mut read) == 0 {
                break;
            }
            out.truncate(start + read as usize);
            if out.len() > MAX {
                close(r, c);
                return Err("The download is too large".into());
            }
        }
        close(r, c);
        Ok(out)
    }
}
