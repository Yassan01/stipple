//! Small Windows helpers: input settings, autostart, process info, input
//! injection for remapped mouse buttons, shell open.

use std::ffi::c_void;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(b: &[u16]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..n])
}

const SAVE: SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS = SPIF_UPDATEINIFILE | SPIF_SENDCHANGE;

/// Windows input settings, as (key, label) pairs; values are integers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Input {
    pub pointer: i64,
    pub epp: bool,
    pub wheel: i64,
    pub swap: bool,
    pub dbl: i64,
    pub rep_delay: i64,
    pub rep_rate: i64,
}

pub fn read_input() -> Input {
    unsafe {
        let mut i = Input::default();
        let mut v: u32 = 10;
        SystemParametersInfoW(SPI_GETMOUSESPEED, 0, &mut v as *mut u32 as *mut c_void, 0);
        i.pointer = v as i64;
        let mut m = [0i32; 3];
        SystemParametersInfoW(SPI_GETMOUSE, 0, m.as_mut_ptr() as *mut c_void, 0);
        i.epp = m[2] != 0;
        let mut w: u32 = 3;
        SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, &mut w as *mut u32 as *mut c_void, 0);
        i.wheel = w as i64;
        i.swap = GetSystemMetrics(SM_SWAPBUTTON) != 0;
        i.dbl = GetDoubleClickTime() as i64;
        let mut d: u32 = 1;
        SystemParametersInfoW(SPI_GETKEYBOARDDELAY, 0, &mut d as *mut u32 as *mut c_void, 0);
        i.rep_delay = d as i64;
        let mut r: u32 = 31;
        SystemParametersInfoW(SPI_GETKEYBOARDSPEED, 0, &mut r as *mut u32 as *mut c_void, 0);
        i.rep_rate = r as i64;
        i
    }
}

pub fn set_input(key: &str, v: i64) {
    unsafe {
        match key {
            "pointer" => {
                SystemParametersInfoW(SPI_SETMOUSESPEED, 0, v.clamp(1, 20) as usize as *mut c_void, SAVE);
            }
            "epp" => {
                let mut m: [i32; 3] = if v != 0 { [6, 10, 1] } else { [0, 0, 0] };
                SystemParametersInfoW(SPI_SETMOUSE, 0, m.as_mut_ptr() as *mut c_void, SAVE);
            }
            "wheel" => {
                SystemParametersInfoW(SPI_SETWHEELSCROLLLINES, v.clamp(1, 100) as u32, null_mut(), SAVE);
            }
            "swap" => {
                SystemParametersInfoW(SPI_SETMOUSEBUTTONSWAP, (v != 0) as u32, null_mut(), SAVE);
            }
            "dbl" => {
                SystemParametersInfoW(SPI_SETDOUBLECLICKTIME, v.clamp(100, 1000) as u32, null_mut(), SAVE);
            }
            "rep_delay" => {
                SystemParametersInfoW(SPI_SETKEYBOARDDELAY, v.clamp(0, 3) as u32, null_mut(), SAVE);
            }
            "rep_rate" => {
                SystemParametersInfoW(SPI_SETKEYBOARDSPEED, v.clamp(0, 31) as u32, null_mut(), SAVE);
            }
            _ => {}
        }
    }
}

pub fn input_value(i: &Input, key: &str) -> i64 {
    match key {
        "pointer" => i.pointer,
        "epp" => i.epp as i64,
        "wheel" => i.wheel,
        "swap" => i.swap as i64,
        "dbl" => i.dbl,
        "rep_delay" => i.rep_delay,
        "rep_rate" => i.rep_rate,
        _ => 0,
    }
}

pub const INPUT_KEYS: [&str; 7] = ["pointer", "epp", "wheel", "swap", "dbl", "rep_delay", "rep_rate"];

// ---- autostart ----

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

pub fn autostart_get() -> bool {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide("Stipple").as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == ERROR_SUCCESS
    }
}

pub fn autostart_set(on: bool) {
    unsafe {
        if on {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            let cmd = wide(&format!("\"{exe}\" --tray"));
            RegSetKeyValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide("Stipple").as_ptr(), REG_SZ, cmd.as_ptr() as *const c_void, (cmd.len() * 2) as u32);
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide("Stipple").as_ptr());
        }
    }
}

/// Is the taskbar light (so the tray icon should be dark)?
pub fn taskbar_light() -> bool {
    unsafe {
        let mut v: u32 = 0;
        let mut size = 4u32;
        let k = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), wide("SystemUsesLightTheme").as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as *mut c_void, &mut size) == ERROR_SUCCESS && v != 0
    }
}

pub fn apps_light() -> bool {
    unsafe {
        let mut v: u32 = 0;
        let mut size = 4u32;
        let k = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), wide("AppsUseLightTheme").as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as *mut c_void, &mut size) == ERROR_SUCCESS && v != 0
    }
}

// ---- processes ----

/// G HUB's processes that talk to devices (lghub_updater is a Windows service
/// that runs whether or not G HUB does).
pub const GHUB: [&str; 3] = ["lghub.exe", "lghub_agent.exe", "lghub_system_tray.exe"];

pub fn process_running(names: &[&str]) -> bool {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let n = from_wide(&e.szExeFile).to_lowercase();
            if names.iter().any(|x| *x == n) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
        found
    }
}

/// File name of the process owning `hwnd`, lower case ("cs2.exe").
pub fn exe_of_window(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit('\\').next().map(|s| s.to_lowercase())
    }
}

pub fn foreground_exe() -> Option<String> {
    unsafe { exe_of_window(GetForegroundWindow()) }
}

/// Give memory back to Windows while the window is closed.
pub fn trim_memory() {
    unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

pub fn open(target: &str) {
    unsafe {
        ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(target).as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
    }
}

/// Opens a web updater. Those talk to the device through WebHID, which
/// Chrome, Edge and other Chromium browsers have and Firefox doesn't, so with
/// a Firefox-family default browser it opens in Edge instead.
/// Opens Explorer with `path` selected (the shell's own call; `explorer
/// /select,` refused Stipple's folder), or just its folder.
pub fn show_in_folder(path: &std::path::Path) {
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    let w = wide(&path.display().to_string());
    let shown = unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as _);
        let pidl = ILCreateFromPathW(w.as_ptr());
        if pidl.is_null() {
            false
        } else {
            let hr = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
            ILFree(pidl);
            hr >= 0
        }
    };
    if !shown {
        if let Some(dir) = path.parent() {
            open(&dir.display().to_string());
        }
    }
}

pub fn open_webhid(url: &str) {
    let k = wide("Software\\Microsoft\\Windows\\Shell\\Associations\\UrlAssociations\\https\\UserChoice");
    let mut buf = [0u16; 128];
    let mut size = (buf.len() * 2) as u32;
    let prog = unsafe {
        if RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), wide("ProgId").as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as *mut c_void, &mut size) == ERROR_SUCCESS {
            from_wide(&buf).to_lowercase()
        } else {
            String::new()
        }
    };
    if ["firefox", "librewolf", "waterfox", "floorp", "zen"].iter().any(|b| prog.contains(b)) {
        open(&format!("microsoft-edge:{url}"));
    } else {
        open(url);
    }
}

/// Starts a program, with the admin prompt if it asks for one, and waits
/// until it closes. Err when it didn't start (also when the prompt was
/// declined).
pub fn run_and_wait(path: &std::path::Path, args: &[String]) -> Result<u32, String> {
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows_sys::Win32::UI::Shell::*;
    let params: Vec<String> = args.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect();
    let (verb, file, params) = (wide("open"), wide(&path.display().to_string()), wide(&params.join(" ")));
    unsafe {
        CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        let mut sei: SHELLEXECUTEINFOW = std::mem::zeroed();
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpParameters = params.as_ptr();
        sei.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut sei) == 0 {
            let e = GetLastError();
            return Err(if e == ERROR_CANCELLED { "The updater wasn't allowed to start".into() } else { format!("The updater didn't start (error {e})") });
        }
        let mut code = 0u32;
        if !sei.hProcess.is_null() {
            WaitForSingleObject(sei.hProcess, INFINITE);
            GetExitCodeProcess(sei.hProcess, &mut code);
            CloseHandle(sei.hProcess);
        }
        Ok(code)
    }
}

pub fn attach_console() {
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(u32::MAX);
    }
}

pub fn dark_title(hwnd: isize, dark: bool) {
    use windows_sys::Win32::Graphics::Dwm::*;
    unsafe {
        let v: i32 = dark as i32;
        DwmSetWindowAttribute(hwnd as HWND, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &v as *const i32 as *const c_void, 4);
    }
}

// ---- input injection (remapped buttons) ----

fn send(inputs: &[INPUT]) {
    unsafe {
        SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn media(vk: u16) {
    if cfg!(test) {
        return; // replay tests never press keys
    }
    let mk = |up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: KEYEVENTF_EXTENDEDKEY | if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 } },
    };
    send(&[mk(false), mk(true)]);
}

/// 2 = middle, 3 = back (X1), 4 = forward (X2)
pub fn mouse_button(b: u8, down: bool) {
    if cfg!(test) {
        return;
    }
    let (flags, data) = match (b, down) {
        (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0u32),
        (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (3, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as u32),
        (3, false) => (MOUSEEVENTF_XUP, XBUTTON1 as u32),
        (4, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as u32),
        (4, false) => (MOUSEEVENTF_XUP, XBUTTON2 as u32),
        _ => return,
    };
    send(&[INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }]);
}

// ---- single instance ----

pub fn already_running() -> bool {
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, wide("Local\\Stipple.SingleInstance").as_ptr());
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        if exists && !h.is_null() {
            CloseHandle(h);
        }
        exists
    }
}

/// Ask the running instance to show its window.
pub fn signal_other_instance(msg: u32) {
    unsafe {
        let w = FindWindowW(wide(crate::tray::CLASS).as_ptr(), std::ptr::null());
        if !w.is_null() {
            PostMessageW(w, msg, 0, 0);
        }
    }
}

/// Bring an existing window to the front (restoring it if minimized).
pub fn focus(hwnd: isize) {
    unsafe {
        let h = hwnd as HWND;
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        SetForegroundWindow(h);
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
