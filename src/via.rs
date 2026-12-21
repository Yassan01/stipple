//! QMK / VIA raw HID (usage page 0xFF60, 32-byte reports) plus Keychron's
//! extensions, including the analog (Hall effect) matrix commands.

use crate::hid::Link;
use std::time::Duration;

pub const VIA_PAGE: u16 = 0xFF60;
pub const VIA_USAGE: u16 = 0x61;

pub mod cmd {
    pub const PROTOCOL_VERSION: u8 = 0x01;
    pub const GET_KEYCODE: u8 = 0x04;
    pub const SET_KEYCODE: u8 = 0x05;
    pub const CUSTOM_SET: u8 = 0x07;
    pub const CUSTOM_GET: u8 = 0x08;
    pub const CUSTOM_SAVE: u8 = 0x09;
    pub const LAYER_COUNT: u8 = 0x11;
    pub const KEYMAP_BUFFER_GET: u8 = 0x12;
    pub const KC_PROTOCOL: u8 = 0xA0;
    pub const KC_FIRMWARE: u8 = 0xA1;
    pub const KC_FEATURES: u8 = 0xA2;
    pub const KC_DEFAULT_LAYER: u8 = 0xA3;
    pub const KC_MISC: u8 = 0xA7;
    pub const KC_ANALOG: u8 = 0xA9;
}

/// Analog matrix sub-commands (byte 1 after 0xA9).
pub mod am {
    pub const VERSION: u8 = 0x01;
    pub const PROFILES_INFO: u8 = 0x10;
    pub const SELECT_PROFILE: u8 = 0x11;
    pub const PROFILE_RAW: u8 = 0x12;
    pub const SET_TRAVEL: u8 = 0x14;
    pub const SET_ADVANCE_MODE: u8 = 0x15;
    pub const SET_SOCD: u8 = 0x16;
    pub const REALTIME_TRAVEL: u8 = 0x30;
    pub const RESET_PROFILE: u8 = 0x1E;
    pub const SAVE_PROFILE: u8 = 0x1F;
}

/// Keychron misc sub-commands (byte 1 after 0xA7): the wireless timers.
pub const MISC_LPM_GET: u8 = 0x0B;
pub const MISC_LPM_SET: u8 = 0x0C;

/// VIA custom value channel for QMK RGB matrix and its value ids.
pub const CH_RGB_MATRIX: u8 = 3;
pub const RGB_BRIGHTNESS: u8 = 1;
pub const RGB_EFFECT: u8 = 2;
pub const RGB_SPEED: u8 = 3;
pub const RGB_COLOR: u8 = 4;

/// One VIA exchange at a time. Replies carry nothing that says who asked, and
/// Windows hands each one to every open handle, so a device report running
/// next to a driver could take the driver's answer for its own, or the other
/// way round.
static EXCHANGE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub struct Via {
    pub link: Link,
    guest: bool,
}

impl Via {
    pub fn new(link: Link) -> Self {
        Via { link, guest: false }
    }

    /// For a short look at a device that a driver may have open too.
    pub fn guest(link: Link) -> Self {
        Via { link, guest: true }
    }

    /// Sends one 32-byte report and returns the echoed reply.
    pub fn send(&self, data: &[u8]) -> Option<[u8; 32]> {
        let mut msg = [0u8; 33];
        let n = data.len().min(32);
        msg[1..1 + n].copy_from_slice(&data[..n]);
        let _turn = EXCHANGE.lock().unwrap_or_else(|e| e.into_inner());
        self.link.flush();
        if !self.link.write(&msg) {
            return None;
        }
        let c0 = data[0];
        let c1 = if c0 == cmd::KC_ANALOG || c0 == cmd::KC_MISC { data.get(1).copied() } else { None };
        let r = self.link.wait(Duration::from_millis(500), |r| {
            !r.is_empty() && (r[0] == c0 || r[0] == 0xFF) && c1.map_or(true, |c| r.len() > 1 && r[1] == c)
        });
        if self.guest {
            // the driver's handle gets this reply too: let it arrive there, to
            // be thrown away before the driver's next request
            std::thread::sleep(Duration::from_millis(5));
        }
        let r = r?;
        if r[0] == 0xFF && c0 != 0xFF {
            return None; // unhandled
        }
        let mut out = [0u8; 32];
        let m = r.len().min(32);
        out[..m].copy_from_slice(&r[..m]);
        Some(out)
    }

    /// Keychron Link (2.4 GHz receiver): (keyboard connected, its VID, PID).
    /// 0xB2, read only; the receiver answers it itself, as for Keychron
    /// Launcher. Little endian: `B2 01 34 34 A1 0E` is 3434:0EA1, connected.
    pub fn receiver_paired(&self) -> Option<(bool, u16, u16)> {
        let r = self.send(&[0xB2])?;
        Some((r[1] != 0, u16::from_le_bytes([r[2], r[3]]), u16::from_le_bytes([r[4], r[5]])))
    }

    /// Keychron Link firmware, e.g. "d.3.0 Jun  7 2024 12:32:18" (0xB3, read only).
    pub fn receiver_firmware(&self) -> Option<String> {
        let r = self.send(&[0xB3])?;
        let s: String = r[1..].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
        Some(s.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    pub fn protocol_version(&self) -> Option<u16> {
        self.send(&[cmd::PROTOCOL_VERSION]).map(|r| u16::from_be_bytes([r[1], r[2]]))
    }

    pub fn layer_count(&self) -> Option<u8> {
        self.send(&[cmd::LAYER_COUNT]).map(|r| r[1])
    }

    pub fn keycode(&self, layer: u8, row: u8, col: u8) -> Option<u16> {
        self.send(&[cmd::GET_KEYCODE, layer, row, col]).map(|r| u16::from_be_bytes([r[4], r[5]]))
    }

    pub fn set_keycode(&self, layer: u8, row: u8, col: u8, kc: u16) -> bool {
        self.send(&[cmd::SET_KEYCODE, layer, row, col, (kc >> 8) as u8, kc as u8]).is_some()
    }

    /// Whole keymap: layers × rows × cols keycodes, read 28 bytes at a time.
    pub fn keymap(&self, layers: u8, rows: u8, cols: u8) -> Option<Vec<u16>> {
        let total = layers as usize * rows as usize * cols as usize * 2;
        let mut bytes = Vec::with_capacity(total);
        while bytes.len() < total {
            let off = bytes.len() as u16;
            let size = (total - bytes.len()).min(28) as u8;
            let r = self.send(&[cmd::KEYMAP_BUFFER_GET, (off >> 8) as u8, off as u8, size])?;
            bytes.extend_from_slice(&r[4..4 + size as usize]);
        }
        Some(bytes.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect())
    }

    pub fn custom_get(&self, ch: u8, id: u8) -> Option<[u8; 32]> {
        self.send(&[cmd::CUSTOM_GET, ch, id])
    }

    pub fn custom_set(&self, ch: u8, id: u8, val: &[u8]) -> bool {
        let mut m = vec![cmd::CUSTOM_SET, ch, id];
        m.extend_from_slice(val);
        self.send(&m).is_some()
    }

    pub fn custom_save(&self, ch: u8) -> bool {
        self.send(&[cmd::CUSTOM_SAVE, ch]).is_some()
    }

    // ---- Keychron ----

    pub fn kc_firmware(&self) -> Option<String> {
        let r = self.send(&[cmd::KC_FIRMWARE])?;
        let s: String = r[1..].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
        Some(s.trim().to_string())
    }

    pub fn kc_features(&self) -> Option<u8> {
        self.send(&[cmd::KC_FEATURES]).map(|r| r[2])
    }

    pub fn kc_default_layer(&self) -> Option<u8> {
        self.send(&[cmd::KC_DEFAULT_LAYER]).map(|r| r[1])
    }

    /// Keychron's misc group: the reply after the echoed command bytes is
    /// a status byte (0 = ok) and the payload.
    pub fn kc_misc(&self, sub: u8, args: &[u8]) -> Option<[u8; 32]> {
        let mut m = vec![cmd::KC_MISC, sub];
        m.extend_from_slice(args);
        self.send(&m)
    }

    /// The wireless timers, in seconds, counted while connected and idle:
    /// backlight off, sleep, and whatever newer firmware adds after them
    /// (the K10 HE has a third). None when the firmware doesn't have them.
    /// Read only.
    pub fn kc_lpm(&self) -> Option<Vec<u16>> {
        let r = self.kc_misc(MISC_LPM_GET, &[])?;
        // the reply is the request buffer, zeros after the timers, and the
        // keyboard never keeps a timer at 0
        let t: Vec<u16> = r[3..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&v| v != 0).take(8).collect();
        (r[2] == 0 && t.len() >= 2).then_some(t)
    }

    /// Writes every timer back, as kc_lpm read them; the keyboard saves them
    /// itself. It refuses backlight under 5 s, sleep under 60 s, and a write
    /// with fewer timers than it has.
    pub fn kc_set_lpm(&self, timers: &[u16]) -> bool {
        let b: Vec<u8> = timers.iter().flat_map(|t| t.to_le_bytes()).collect();
        self.kc_misc(MISC_LPM_SET, &b).is_some_and(|r| r[2] == 0)
    }

    pub fn am(&self, sub: u8, args: &[u8]) -> Option<[u8; 32]> {
        let mut m = vec![cmd::KC_ANALOG, sub];
        m.extend_from_slice(args);
        self.send(&m)
    }

    /// Commands that answer with a status byte: true when it's 0 (ok).
    pub fn am_ok(&self, sub: u8, args: &[u8]) -> bool {
        matches!(self.am(sub, args), Some(r) if r[2] == 0)
    }

    /// One key's live travel (0x30): (travel in 1/60 mm, pressed). The
    /// reply is [status, row, col, travel in 0.1 mm, travel, value (2),
    /// zero (2), full (2), 0x11 when pressed else 0x10].
    pub fn am_travel(&self, row: u8, col: u8) -> Option<(u8, bool)> {
        let r = self.am(am::REALTIME_TRAVEL, &[row, col])?;
        (r[2] == 0 && r[3] == row && r[4] == col).then(|| (r[6], r[13] == 0x11))
    }

    /// (current profile, profile count, profile size, OKMC slots, SOCD slots)
    pub fn am_profiles(&self) -> Option<(u8, u8, u16, u8, u8)> {
        let r = self.am(am::PROFILES_INFO, &[])?;
        Some((r[2], r[3], u16::from_le_bytes([r[4], r[5]]), r[6], r[7]))
    }

    pub fn am_profile_raw(&self, profile: u8, size: u16) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(size as usize);
        while out.len() < size as usize {
            let off = out.len() as u16;
            let n = (size as usize - out.len()).min(26) as u8;
            let r = self.am(am::PROFILE_RAW, &[profile, off as u8, (off >> 8) as u8, n])?;
            out.extend_from_slice(&r[6..6 + n as usize]);
        }
        Some(out)
    }

    /// Sets travel for the whole profile (`keys` = None, mode must be 1 or 2)
    /// or for the keys in `keys` (rows × 21 cols).
    pub fn am_set_travel(&self, profile: u8, mode: u8, act: u8, sens: u8, rls: u8, keys: Option<&[(u8, u8)]>) -> bool {
        let mut a = vec![profile, mode, act.clamp(1, 39), sens, rls, keys.is_none() as u8];
        let mut masks = [0u32; 6];
        if let Some(ks) = keys {
            for &(r, c) in ks {
                if (r as usize) < 6 && c < 24 {
                    masks[r as usize] |= 1 << c;
                }
            }
        }
        for m in masks {
            let b = m.to_le_bytes();
            a.extend_from_slice(&b[..3]);
        }
        self.am_ok(am::SET_TRAVEL, &a)
    }

    pub fn am_set_socd(&self, profile: u8, k1: (u8, u8), k2: (u8, u8), index: u8, kind: u8) -> bool {
        self.am_ok(am::SET_SOCD, &[profile, k1.0, k1.1, k2.0, k2.1, index, kind])
    }

    pub fn am_save(&self, profile: u8) -> bool {
        self.am_ok(am::SAVE_PROFILE, &[profile])
    }

    pub fn am_select(&self, profile: u8) -> bool {
        self.am_ok(am::SELECT_PROFILE, &[profile])
    }
}

/// One key's analog settings, unpacked from the firmware's 32-bit field.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KeyCfg {
    pub mode: u8,   // 0 follow global, 1 regular, 2 rapid trigger, 3 DKS, ...
    pub act: u8,    // actuation point, 0.1 mm
    pub sens: u8,   // rapid trigger press sensitivity, 0.1 mm... see scale
    pub rls: u8,    // rapid trigger release sensitivity
    pub adv: u8,
    pub adv_data: u8,
}

impl KeyCfg {
    pub fn from_u32(v: u32) -> Self {
        KeyCfg {
            mode: (v & 0x3) as u8,
            act: ((v >> 2) & 0x3F) as u8,
            sens: ((v >> 8) & 0x3F) as u8,
            rls: ((v >> 14) & 0x3F) as u8,
            adv: ((v >> 20) & 0xF) as u8,
            adv_data: (v >> 24) as u8,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SocdPair {
    pub k1: (u8, u8),
    pub k2: (u8, u8),
    pub kind: u8,
}

/// Parsed analog profile (global config, per-key configs, SOCD pairs, name).
#[derive(Clone, Debug, Default)]
pub struct AnalogProfile {
    pub global: KeyCfg,
    pub keys: Vec<KeyCfg>, // rows × 21
    pub socd: Vec<SocdPair>,
    pub name: String,
}

pub const AM_ROWS: usize = 6;
pub const AM_COLS: usize = 21;

impl AnalogProfile {
    pub fn parse(raw: &[u8], okmc: usize, socd: usize) -> Option<Self> {
        let u = |o: usize| -> Option<u32> { raw.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) };
        let mut p = AnalogProfile { global: KeyCfg::from_u32(u(0)?), ..Default::default() };
        let mut o = 4;
        for _ in 0..AM_ROWS * AM_COLS {
            p.keys.push(KeyCfg::from_u32(u(o)?));
            o += 4;
        }
        o += okmc * 19;
        for _ in 0..socd {
            let b = raw.get(o..o + 3)?;
            // packed: key1 row:3 col:5, key2 row:3 col:5, type
            let k1 = (b[0] & 0x7, b[0] >> 3);
            let k2 = (b[1] & 0x7, b[1] >> 3);
            if b[2] != 0 {
                p.socd.push(SocdPair { k1, k2, kind: b[2] });
            }
            o += 3;
        }
        if let Some(n) = raw.get(o..o + 30) {
            p.name = n.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
        }
        Some(p)
    }

    pub fn key(&self, r: usize, c: usize) -> KeyCfg {
        let k = self.keys.get(r * AM_COLS + c).copied().unwrap_or_default();
        if k.mode == 0 {
            KeyCfg { adv: k.adv, adv_data: k.adv_data, ..self.global }
        } else {
            k
        }
    }
}
