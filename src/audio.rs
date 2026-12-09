//! Windows sound endpoints (volume, mute) and spoken announcements, through
//! the COM interfaces Windows already ships (MMDevice API, SAPI). No crates,
//! and nothing is loaded until a page or a button press needs it.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::core::{GUID, HRESULT};
use std::time::{Duration, Instant};
use windows_sys::Win32::Media::Audio::{
    waveOutClose, waveOutGetDevCapsW, waveOutGetNumDevs, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite, CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVEOUTCAPSW, WAVE_MAPPER, WHDR_DONE,
};
use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};

type P = *mut c_void;

const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xBCDE0395_E52F_467C_8E3D_C4579291692E);
const IID_IMM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xA95664D2_9614_4F35_A746_DE8DB63617E6);
const IID_IAUDIO_ENDPOINT_VOLUME: GUID = GUID::from_u128(0x5CDF2C82_841E_4546_9722_0CF74078229A);
const CLSID_SP_VOICE: GUID = GUID::from_u128(0x96749377_3391_11D2_9EE3_00C04F797396);
const IID_ISP_VOICE: GUID = GUID::from_u128(0x6C44DF74_72B9_4992_A1EC_EF996E0422D4);
const CLSID_SP_MM_AUDIO_OUT: GUID = GUID::from_u128(0xA8C680EB_3D32_11D2_9EE7_00C04F797396);
const IID_ISP_MM_SYS_AUDIO: GUID = GUID::from_u128(0x15806F6E_1D70_4B48_98E6_3B1A007509AB);

#[repr(C)]
struct PropKey {
    fmtid: GUID,
    pid: u32,
}
const PKEY_DEVICE_FRIENDLY_NAME: PropKey = PropKey { fmtid: GUID::from_u128(0xA45C254E_DF1C_4EFD_8020_67D146A850E0), pid: 14 };

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Flow {
    /// headphones / speakers
    Render = 0,
    /// microphone
    Capture = 1,
}

/// Vtable slot `i` of COM object `p`, as the function type `F`.
unsafe fn slot<F: Copy>(p: P, i: usize) -> F {
    let vt = *(p as *const *const usize);
    std::mem::transmute_copy(&*vt.add(i))
}

/// An owned COM pointer, released on drop.
struct Com(P);

impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let release: extern "system" fn(P) -> u32 = slot(self.0, 2);
                release(self.0);
            }
        }
    }
}

/// The part of a device name Windows also puts in its sound device names:
/// "G733" for "G733 Gaming Headset". The first word with a digit in it, else
/// the whole name.
pub fn hint(name: &str) -> String {
    name.split_whitespace().find(|w| w.chars().any(|c| c.is_ascii_digit())).unwrap_or(name).to_string()
}

/// COM on the UI thread. Slint's winit backend has usually set up an STA
/// already, in which case this is a no-op.
fn init_ui_thread() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    DONE.with(|d| {
        if !d.get() {
            unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
            d.set(true);
        }
    });
}

/// One Windows sound endpoint's master volume and mute.
pub struct Endpoint {
    vol: Com,
    pub name: String,
}

/// The active endpoint whose name contains `hint`, e.g. "Speakers (G733
/// Gaming Headset)" for "G733". Call it on the UI thread only.
pub fn find(flow: Flow, hint: &str) -> Option<Endpoint> {
    init_ui_thread();
    find_in(flow, hint)
}

/// `find` for a thread that has set up COM itself.
fn find_in(flow: Flow, hint: &str) -> Option<Endpoint> {
    if hint.is_empty() {
        return None;
    }
    let hint = hint.to_lowercase();
    unsafe {
        let mut e: P = null_mut();
        if CoCreateInstance(&CLSID_MM_DEVICE_ENUMERATOR, null_mut(), CLSCTX_ALL, &IID_IMM_DEVICE_ENUMERATOR, &mut e) < 0 {
            return None;
        }
        let e = Com(e);
        // IMMDeviceEnumerator::EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)
        let enum_endpoints: extern "system" fn(P, i32, u32, *mut P) -> HRESULT = slot(e.0, 3);
        let mut col: P = null_mut();
        if enum_endpoints(e.0, flow as i32, 1, &mut col) < 0 {
            return None;
        }
        let col = Com(col);
        let get_count: extern "system" fn(P, *mut u32) -> HRESULT = slot(col.0, 3);
        let item: extern "system" fn(P, u32, *mut P) -> HRESULT = slot(col.0, 4);
        let mut n = 0u32;
        get_count(col.0, &mut n);
        for i in 0..n {
            let mut dev: P = null_mut();
            if item(col.0, i, &mut dev) < 0 {
                continue;
            }
            let dev = Com(dev);
            let Some(name) = friendly_name(dev.0) else { continue };
            if !name.to_lowercase().contains(&hint) {
                continue;
            }
            // IMMDevice::Activate(IID_IAudioEndpointVolume)
            let activate: extern "system" fn(P, *const GUID, u32, *const c_void, *mut P) -> HRESULT = slot(dev.0, 3);
            let mut vol: P = null_mut();
            if activate(dev.0, &IID_IAUDIO_ENDPOINT_VOLUME, CLSCTX_ALL, null(), &mut vol) < 0 {
                continue;
            }
            return Some(Endpoint { vol: Com(vol), name });
        }
    }
    None
}

unsafe fn friendly_name(dev: P) -> Option<String> {
    // IMMDevice::OpenPropertyStore(STGM_READ)
    let open: extern "system" fn(P, u32, *mut P) -> HRESULT = slot(dev, 4);
    let mut ps: P = null_mut();
    if open(dev, 0, &mut ps) < 0 {
        return None;
    }
    let ps = Com(ps);
    // IPropertyStore::GetValue -> PROPVARIANT (24 bytes on x64: vt, then the value at +8)
    let get: extern "system" fn(P, *const PropKey, *mut [u64; 3]) -> HRESULT = slot(ps.0, 5);
    let mut pv = [0u64; 3];
    if get(ps.0, &PKEY_DEVICE_FRIENDLY_NAME, &mut pv) < 0 {
        return None;
    }
    let s = pv[1] as *mut u16;
    if pv[0] as u16 != 31 || s.is_null() {
        return None; // not VT_LPWSTR
    }
    let mut len = 0;
    while *s.add(len) != 0 {
        len += 1;
    }
    let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
    CoTaskMemFree(s as *const c_void);
    Some(out)
}

impl Endpoint {
    /// 0.0 ..= 1.0, the number Windows' own volume slider shows.
    pub fn volume(&self) -> Option<f32> {
        let mut v = 0f32;
        let f: extern "system" fn(P, *mut f32) -> HRESULT = unsafe { slot(self.vol.0, 9) };
        (f(self.vol.0, &mut v) >= 0).then_some(v)
    }

    pub fn set_volume(&self, v: f32) -> bool {
        let f: extern "system" fn(P, f32, *const GUID) -> HRESULT = unsafe { slot(self.vol.0, 7) };
        f(self.vol.0, v.clamp(0.0, 1.0), null()) >= 0
    }

    pub fn muted(&self) -> Option<bool> {
        let mut m = 0i32;
        let f: extern "system" fn(P, *mut i32) -> HRESULT = unsafe { slot(self.vol.0, 15) };
        (f(self.vol.0, &mut m) >= 0).then_some(m != 0)
    }

    pub fn set_muted(&self, on: bool) -> bool {
        let f: extern "system" fn(P, i32, *const GUID) -> HRESULT = unsafe { slot(self.vol.0, 14) };
        f(self.vol.0, on as i32, null()) >= 0
    }
}

// ---------- spoken prompts ----------

/// Voice clips built into the exe from assets/voice/*.wav (see build.rs).
/// They are recorded once with a neural text-to-speech model
/// (tools/voice/make-voice.ps1); when there are none, Windows' own voice
/// reads the text instead.
mod clips {
    include!(concat!(env!("OUT_DIR"), "/voice.rs"));
}

/// What the headset can say, the same set G HUB has (battery in 10 % steps,
/// full, low) plus the mute button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Prompt {
    Battery(u8),
    BatteryLow,
    MicMuted,
    MicOn,
}

impl Prompt {
    fn clip(self) -> String {
        match self {
            Prompt::Battery(p) if p >= 95 => "battery_full".into(),
            Prompt::Battery(p) if p < 10 => "battery_low".into(),
            Prompt::Battery(p) => format!("battery_{}", ((p as u32 + 5) / 10 * 10).clamp(10, 90)),
            Prompt::BatteryLow => "battery_low".into(),
            Prompt::MicMuted => "mic_muted".into(),
            Prompt::MicOn => "mic_on".into(),
        }
    }

    fn text(self) -> String {
        match self {
            Prompt::Battery(p) => format!("Battery {p} percent"),
            Prompt::BatteryLow => "Battery low".into(),
            Prompt::MicMuted => "Microphone muted".into(),
            Prompt::MicOn => "Microphone on".into(),
        }
    }
}

/// The built-in clip called `name`, if this build has one.
pub fn clip(name: &str) -> Option<&'static [u8]> {
    clips::CLIPS.iter().find(|c| c.0 == name).map(|c| c.1)
}

/// One prompt at a time, in the order they were asked for.
static SPEAKING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Plays `p` in the headset whose sound device name contains `hint` (else
/// the default device). Returns at once; playback runs on its own
/// short-lived thread.
pub fn prompt(p: Prompt, hint: String) {
    if cfg!(test) {
        return; // replay tests never make a sound
    }
    std::thread::spawn(move || {
        let log = speak_prompt(p, &hint);
        crate::trace!("prompt {p:?} on {hint:?}: {}", log.trim_end().replace('\n', "; "));
        crate::winsys::trim_memory();
    });
}

fn speak_prompt(p: Prompt, hint: &str) -> String {
    let _one = SPEAKING.lock();
    match p {
        Prompt::MicMuted | Prompt::MicOn => play(&tones(p == Prompt::MicMuted), wave_out(hint)),
        _ => match clip(&p.clip()) {
            Some(wav) => play(wav, wave_out(hint)),
            None => say_now(&p.text(), hint),
        },
    }
}

/// The mute sound G HUB's headsets make: two short tones, high then low when
/// the mic goes off, low then high when it comes back. Made here (a WAV in
/// memory) rather than stored.
fn tones(muted: bool) -> Vec<u8> {
    const RATE: u32 = 24_000;
    let (hi, lo) = (587.0f32, 392.0f32); // D5 and G4, a fifth apart
    let ms = |m: u32| (RATE * m / 1000) as usize;
    let pi = std::f32::consts::PI;
    let mut pcm: Vec<i16> = vec![0; ms(120)]; // the headset wakes up on the first samples
    for (i, f) in (if muted { [hi, lo] } else { [lo, hi] }).into_iter().enumerate() {
        if i > 0 {
            pcm.extend(std::iter::repeat_n(0, ms(25)));
        }
        // Soft rather than beepy: a slow rise, a fall through the note like a
        // struck bell and a long fade, at a modest level (a flat, loud sine
        // sounds harsh in a headset).
        let (n, rise, fall) = (ms(130), ms(15), ms(35));
        for s in 0..n {
            let t = s as f32 / RATE as f32;
            let mut env = (-t / 0.11).exp();
            if s < rise {
                env *= 0.5 - 0.5 * (s as f32 / rise as f32 * pi).cos();
            }
            let left = n - 1 - s;
            if left < fall {
                env *= 0.5 - 0.5 * (left as f32 / fall as f32 * pi).cos();
            }
            pcm.push(((2.0 * pi * f * t).sin() * env * 0.16 * 32767.0) as i16);
        }
    }
    pcm.extend(std::iter::repeat_n(0, ms(40)));
    let data = (pcm.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + data as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    pcm.iter().for_each(|s| w.extend_from_slice(&s.to_le_bytes()));
    w
}

/// The mute button: flips the headset microphone's mute in Windows (for a
/// USB headset Windows passes it on to the headset itself), then says which
/// way it went.
pub fn toggle_mic(hint: String, speak: bool) {
    if cfg!(test) {
        return;
    }
    std::thread::spawn(move || {
        let m = toggle_mic_now(&hint);
        crate::trace!("mic on {hint:?}: muted {m:?}");
        if let (Some(m), true) = (m, speak) {
            speak_prompt(if m { Prompt::MicMuted } else { Prompt::MicOn }, &hint);
        }
        crate::winsys::trim_memory();
    });
}

/// Flips the mute of the microphone whose name contains `hint`; the new
/// state (true = muted). Sets up COM for this thread itself.
pub fn toggle_mic_now(hint: &str) -> Option<bool> {
    unsafe {
        CoInitializeEx(null(), COINIT_MULTITHREADED as u32);
        let r = find_in(Flow::Capture, hint).and_then(|e| {
            let m = !e.muted()?;
            e.set_muted(m).then_some(m)
        });
        CoUninitialize();
        r
    }
}

/// Speaks synchronously on this thread and returns what each step did, for
/// `stipple --say`. A clip name (`battery_50`) plays that clip.
pub fn say_now(text: &str, hint: &str) -> String {
    if let Some(wav) = clip(text) {
        return play(wav, wave_out(hint));
    }
    if text == "mic_muted" || text == "mic_on" {
        return play(&tones(text == "mic_muted"), wave_out(hint));
    }
    unsafe {
        CoInitializeEx(null(), COINIT_MULTITHREADED as u32);
        let log = speak(text, hint);
        CoUninitialize();
        log
    }
}

/// The built-in clips and the mute tones with their format, for `stipple
/// --voice`; with `save`, also written there as WAV files. Plays nothing.
pub fn clip_report(save: Option<&std::path::Path>) -> String {
    let mut s = String::new();
    if clips::CLIPS.is_empty() {
        s += "no voice clips in this build; prompts use the Windows voice\n";
    }
    let made = [("mic_muted", tones(true)), ("mic_on", tones(false))];
    let made: Vec<(&str, &[u8])> = made.iter().map(|(n, w)| (*n, w.as_slice())).collect();
    for &(name, wav) in clips::CLIPS.iter().chain(made.iter()) {
        if let Some(dir) = save {
            let _ = std::fs::create_dir_all(dir);
            if let Err(e) = std::fs::write(dir.join(format!("{name}.wav")), wav) {
                s += &format!("{name}: {e}\n");
            }
        }
        match parse_wav(wav) {
            Some((f, data)) if f.wFormatTag == 1 => {
                let secs = data.len() as f32 / f.nAvgBytesPerSec.max(1) as f32;
                s += &format!("{name:<14} {} Hz, {} bit, {} ch, {secs:.2} s, {} KB\n", { f.nSamplesPerSec }, { f.wBitsPerSample }, { f.nChannels }, wav.len() / 1024);
            }
            _ => s += &format!("{name:<14} not a PCM WAV file\n"),
        }
    }
    s
}

/// The format and samples of a PCM WAV file.
fn parse_wav(b: &[u8]) -> Option<(WAVEFORMATEX, &[u8])> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |s: &[u8], i: usize| u16::from_le_bytes([s[i], s[i + 1]]);
    let u32_at = |s: &[u8], i: usize| u32::from_le_bytes([s[i], s[i + 1], s[i + 2], s[i + 3]]);
    let mut fmt = None;
    let mut i = 12;
    while i + 8 <= b.len() {
        let n = u32_at(b, i + 4) as usize;
        let body = &b[i + 8..(i + 8 + n).min(b.len())];
        match &b[i..i + 4] {
            b"fmt " if body.len() >= 16 => {
                fmt = Some(WAVEFORMATEX {
                    wFormatTag: u16_at(body, 0),
                    nChannels: u16_at(body, 2),
                    nSamplesPerSec: u32_at(body, 4),
                    nAvgBytesPerSec: u32_at(body, 8),
                    nBlockAlign: u16_at(body, 12),
                    wBitsPerSample: u16_at(body, 14),
                    cbSize: 0,
                })
            }
            b"data" => return Some((fmt?, body)),
            _ => {}
        }
        i += 8 + n + (n & 1);
    }
    None
}

/// Plays a PCM WAV file on waveOut device `dev` (else the default one) and
/// waits for it to finish.
fn play(wav: &[u8], dev: Option<u32>) -> String {
    let Some((fmt, data)) = parse_wav(wav).filter(|(f, _)| f.wFormatTag == 1) else {
        return "not a PCM WAV file\n".into();
    };
    unsafe {
        let mut h: HWAVEOUT = null_mut();
        let r = waveOutOpen(&mut h, dev.unwrap_or(WAVE_MAPPER), &fmt, 0, 0, CALLBACK_NULL);
        if r != 0 {
            return format!("waveOutOpen({dev:?}) failed: {r}\n");
        }
        let mut hdr: WAVEHDR = std::mem::zeroed();
        hdr.lpData = data.as_ptr() as *mut u8; // only read
        hdr.dwBufferLength = data.len() as u32;
        let size = std::mem::size_of::<WAVEHDR>() as u32;
        let mut log = format!("playing on device {dev:?}\n");
        if waveOutPrepareHeader(h, &mut hdr, size) == 0 {
            let w = waveOutWrite(h, &mut hdr, size);
            if w == 0 {
                let end = Instant::now() + Duration::from_secs(15);
                // the driver sets WHDR_DONE when the buffer has played
                while std::ptr::addr_of!(hdr.dwFlags).read_unaligned() & WHDR_DONE == 0 && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(15));
                }
            } else {
                log += &format!("waveOutWrite failed: {w}\n");
            }
            waveOutReset(h);
            waveOutUnprepareHeader(h, &mut hdr, size);
        }
        waveOutClose(h);
        log
    }
}

unsafe fn speak(text: &str, hint: &str) -> String {
    let mut log = String::new();
    let mut v: P = null_mut();
    let hr = CoCreateInstance(&CLSID_SP_VOICE, null_mut(), CLSCTX_ALL, &IID_ISP_VOICE, &mut v);
    log += &format!("voice {hr:#010X}\n");
    if hr < 0 {
        return log;
    }
    let voice = Com(v);
    let dev = wave_out(hint);
    log += &format!("output device for {hint:?}: {dev:?}\n");
    if let Some(id) = dev {
        let mut a: P = null_mut();
        let hr = CoCreateInstance(&CLSID_SP_MM_AUDIO_OUT, null_mut(), CLSCTX_ALL, &IID_ISP_MM_SYS_AUDIO, &mut a);
        log += &format!("audio out {hr:#010X}\n");
        if hr >= 0 {
            let a = Com(a);
            // ISpMMSysAudio::SetDeviceId, then ISpVoice::SetOutput(audio, allow format changes)
            let set_id: extern "system" fn(P, u32) -> HRESULT = slot(a.0, 27);
            let hr = set_id(a.0, id);
            log += &format!("set device {hr:#010X}\n");
            if hr >= 0 {
                let set_output: extern "system" fn(P, P, i32) -> HRESULT = slot(voice.0, 13);
                log += &format!("set output {:#010X}\n", set_output(voice.0, a.0, 1));
            }
        }
    }
    // Prefer an English voice (the words are English) but take whatever the
    // system has. SPF_IS_XML = 8, synchronous.
    let xml = format!("<voice optional=\"Language=409\">{}</voice>", text.replace('&', "&amp;").replace('<', "&lt;"));
    let w: Vec<u16> = xml.encode_utf16().chain([0]).collect();
    let speak: extern "system" fn(P, *const u16, u32, *mut u32) -> HRESULT = slot(voice.0, 20);
    log += &format!("speak {:#010X}\n", speak(voice.0, w.as_ptr(), 8, null_mut()));
    log
}

/// The waveOut device number whose name contains `hint`.
fn wave_out(hint: &str) -> Option<u32> {
    if hint.is_empty() {
        return None;
    }
    let hint = hint.to_lowercase();
    let n = unsafe { waveOutGetNumDevs() };
    (0..n).find(|&i| {
        let mut caps: WAVEOUTCAPSW = unsafe { std::mem::zeroed() };
        if unsafe { waveOutGetDevCapsW(i as usize, &mut caps, std::mem::size_of::<WAVEOUTCAPSW>() as u32) } != 0 {
            return false;
        }
        let pname = caps.szPname; // packed struct: copy out before borrowing
        let len = pname.iter().position(|&c| c == 0).unwrap_or(pname.len());
        String::from_utf16_lossy(&pname[..len]).to_lowercase().contains(&hint)
    })
}
