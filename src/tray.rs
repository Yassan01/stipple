//! Our own notification-area icon on a small thread with a hidden window.
//! The same window receives profile hotkeys, device-change broadcasts and
//! the foreground-window hook, so nothing ever polls.

use crate::winsys::{exe_of_window, wide};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "StippleTray";
pub const WM_TRAY: u32 = WM_APP + 1;
pub const WM_SHOW: u32 = WM_APP + 2;
const WM_REFRESH: u32 = WM_APP + 3;
const WM_QUIT_TRAY: u32 = WM_APP + 4;
/// Another instance asks this one to quit (`stipple --quit`).
pub const WM_QUIT_REQ: u32 = WM_APP + 5;

#[derive(Debug, Clone)]
pub enum Event {
    Open,
    Quit,
    Profile(usize),
    CheckUpdates,
    Foreground(String),
    DevicesChanged,
    BalloonClick,
    ThemeChanged,
}

#[derive(Default)]
pub struct State {
    pub tip: String,
    pub profiles: Vec<String>,
    pub active: usize,
    pub lines: Vec<String>,
    pub balloon: Option<(String, String)>,
    pub hotkeys: bool,
    hotkeys_on: usize,
}

struct Shared {
    cb: Box<dyn Fn(Event) + Send + Sync>,
    state: Mutex<State>,
    hwnd: AtomicIsize,
    last_fg: Mutex<String>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

pub fn start(cb: impl Fn(Event) + Send + Sync + 'static) {
    let _ = SHARED.set(Shared { cb: Box::new(cb), state: Mutex::new(State::default()), hwnd: AtomicIsize::new(0), last_fg: Mutex::new(String::new()) });
    std::thread::Builder::new().name("tray".into()).stack_size(256 * 1024).spawn(run).unwrap();
}

/// Change what the tray shows; safe from any thread.
pub fn update(f: impl FnOnce(&mut State)) {
    if let Some(s) = SHARED.get() {
        f(&mut s.state.lock().unwrap());
        let h = s.hwnd.load(Ordering::Relaxed);
        if h != 0 {
            unsafe { PostMessageW(h as HWND, WM_REFRESH, 0, 0) };
        }
    }
}

pub fn stop() {
    if let Some(s) = SHARED.get() {
        let h = s.hwnd.load(Ordering::Relaxed);
        if h != 0 {
            unsafe { SendMessageW(h as HWND, WM_QUIT_TRAY, 0, 0) };
        }
    }
}

fn emit(e: Event) {
    if let Some(s) = SHARED.get() {
        (s.cb)(e);
    }
}

/// The logo as RGBA pixels: a 3×3 dot matrix, some dots faint.
pub fn logo_rgba(size: u32, rgb: [u8; 3]) -> Vec<u8> {
    const OP: [f32; 9] = [1.0, 1.0, 0.3, 0.3, 1.0, 0.3, 0.3, 1.0, 1.0];
    let s = size as f32;
    let pos = [2.0 / 15.0, 7.5 / 15.0, 13.0 / 15.0];
    let r = s * 1.75 / 15.0;
    let mut px = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut a = 0f32;
            for (i, op) in OP.iter().enumerate() {
                let (cx, cy) = (pos[i % 3] * s, pos[i / 3] * s);
                let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                let cov = (r - d + 0.5).clamp(0.0, 1.0);
                a = a.max(cov * op);
            }
            let o = ((y * size + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], (a * 255.0) as u8]);
        }
    }
    px
}

fn make_icon() -> HICON {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON).max(16) as u32;
        let light = crate::winsys::taskbar_light();
        let rgb = if light { [0x12, 0x12, 0x11] } else { [0xF2, 0xF2, 0xEE] };
        let rgba = logo_rgba(size, rgb);
        // to BGRA
        let mut bgra = rgba.clone();
        for p in bgra.chunks_mut(4) {
            p.swap(0, 2);
        }
        let color = CreateBitmap(size as i32, size as i32, 1, 32, bgra.as_ptr() as *const c_void);
        let mask_bits = vec![0u8; (size.div_ceil(16) * 2 * size) as usize];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, mask_bits.as_ptr() as *const c_void);
        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }
}

fn copy_w(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

unsafe fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut n: NOTIFYICONDATAW = std::mem::zeroed();
    n.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    n.hWnd = hwnd;
    n.uID = 1;
    n
}

unsafe fn add_icon(hwnd: HWND, icon: HICON) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    n.uCallbackMessage = WM_TRAY;
    n.hIcon = icon;
    copy_w(&mut n.szTip, "Stipple");
    Shell_NotifyIconW(NIM_ADD, &n);
    n.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    Shell_NotifyIconW(NIM_SETVERSION, &n);
}

static ICON: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);

fn run() {
    unsafe {
        let hinst = GetModuleHandleW(null());
        let cls = wide(CLASS);
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: cls.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(0, cls.as_ptr(), cls.as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
        if hwnd.is_null() {
            return;
        }
        TASKBAR_CREATED.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) as isize, Ordering::Relaxed);
        let icon = make_icon();
        ICON.store(icon as isize, Ordering::Relaxed);
        add_icon(hwnd, icon);

        let mut f: DEV_BROADCAST_DEVICEINTERFACE_W = std::mem::zeroed();
        f.dbcc_size = std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32;
        f.dbcc_devicetype = DBT_DEVTYP_DEVICEINTERFACE;
        f.dbcc_classguid = GUID_DEVINTERFACE_HID;
        RegisterDeviceNotificationW(hwnd, &f as *const _ as *const c_void, DEVICE_NOTIFY_WINDOW_HANDLE);
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, null_mut(), Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);

        if let Some(s) = SHARED.get() {
            s.hwnd.store(hwnd as isize, Ordering::Relaxed);
        }
        refresh(hwnd);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(exe) = exe_of_window(hwnd) {
        if let Some(s) = SHARED.get() {
            let mut last = s.last_fg.lock().unwrap();
            if *last != exe {
                last.clone_from(&exe);
                drop(last);
                emit(Event::Foreground(exe));
            }
        }
    }
}

unsafe fn refresh(hwnd: HWND) {
    let Some(s) = SHARED.get() else { return };
    let mut st = s.state.lock().unwrap();
    let mut n = nid(hwnd);
    n.uFlags = NIF_TIP | NIF_SHOWTIP;
    copy_w(&mut n.szTip, if st.tip.is_empty() { "Stipple" } else { &st.tip });
    if let Some((t, b)) = st.balloon.take() {
        n.uFlags |= NIF_INFO;
        copy_w(&mut n.szInfoTitle, &t);
        copy_w(&mut n.szInfo, &b);
        n.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
    }
    Shell_NotifyIconW(NIM_MODIFY, &n);
    // Profile hotkeys: Ctrl+Alt+Shift+1…9 (plain Ctrl+Alt is AltGr on many layouts)
    let want = if st.hotkeys { st.profiles.len().min(9) } else { 0 };
    if want != st.hotkeys_on {
        for i in 0..st.hotkeys_on {
            UnregisterHotKey(hwnd, i as i32 + 1);
        }
        for i in 0..want {
            RegisterHotKey(hwnd, i as i32 + 1, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, 0x31 + i as u32);
        }
        st.hotkeys_on = want;
    }
}

unsafe fn menu(hwnd: HWND) {
    let Some(s) = SHARED.get() else { return };
    let m = CreatePopupMenu();
    let add = |id: usize, text: &str, flags: u32| {
        let w = wide(text);
        AppendMenuW(m, flags, id, w.as_ptr());
    };
    {
        let st = s.state.lock().unwrap();
        add(1, "Open Stipple", MF_STRING);
        add(0, "", MF_SEPARATOR);
        for l in &st.lines {
            add(0, l, MF_STRING | MF_GRAYED);
        }
        if !st.lines.is_empty() {
            add(0, "", MF_SEPARATOR);
        }
        for (i, p) in st.profiles.iter().enumerate() {
            add(100 + i, p, MF_STRING | if i == st.active { MF_CHECKED } else { 0 });
        }
        add(0, "", MF_SEPARATOR);
        add(3, "Check for updates", MF_STRING);
        add(2, "Quit", MF_STRING);
    }
    SetMenuDefaultItem(m, 1, 0);
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, null());
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(m);
    match id {
        1 => emit(Event::Open),
        2 => emit(Event::Quit),
        3 => emit(Event::CheckUpdates),
        i if i >= 100 => emit(Event::Profile(i as usize - 100)),
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            match (lp & 0xFFFF) as u32 {
                WM_LBUTTONUP => emit(Event::Open),
                WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd),
                NIN_BALLOONUSERCLICK => emit(Event::BalloonClick),
                _ => {}
            }
            0
        }
        WM_SHOW => {
            emit(Event::Open);
            0
        }
        WM_QUIT_REQ => {
            emit(Event::Quit);
            0
        }
        WM_REFRESH => {
            refresh(hwnd);
            0
        }
        WM_HOTKEY => {
            if wp >= 1 {
                emit(Event::Profile(wp - 1));
            }
            0
        }
        WM_DEVICECHANGE => {
            if wp == DBT_DEVICEARRIVAL as usize || wp == DBT_DEVICEREMOVECOMPLETE as usize {
                emit(Event::DevicesChanged);
            }
            1
        }
        WM_SETTINGCHANGE => {
            if lp != 0 {
                let p = lp as *const u16;
                let mut len = 0;
                while *p.add(len) != 0 && len < 64 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                if s == "ImmersiveColorSet" {
                    let old = ICON.swap(make_icon() as isize, Ordering::Relaxed);
                    let mut n = nid(hwnd);
                    n.uFlags = NIF_ICON;
                    n.hIcon = ICON.load(Ordering::Relaxed) as HICON;
                    Shell_NotifyIconW(NIM_MODIFY, &n);
                    if old != 0 {
                        DestroyIcon(old as HICON);
                    }
                    emit(Event::ThemeChanged);
                }
            }
            0
        }
        WM_QUIT_TRAY => {
            let n = nid(hwnd);
            Shell_NotifyIconW(NIM_DELETE, &n);
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        m if m as isize == TASKBAR_CREATED.load(Ordering::Relaxed) && m != 0 => {
            add_icon(hwnd, ICON.load(Ordering::Relaxed) as HICON);
            refresh(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
