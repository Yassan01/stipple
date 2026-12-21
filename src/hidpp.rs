//! Logitech HID++ 2.0. One `Hidpp` per paired device (a receiver slot or a
//! direct device). Feature indices are discovered once and cached.

use crate::hid::Link;
use std::time::Duration;

/// Our software id. G HUB uses others, so responses don't get mixed up.
pub const SW_ID: u8 = 0x0B;
pub const LONG: u8 = 0x11;

pub mod feat {
    pub const ROOT: u16 = 0x0000;
    pub const FEATURE_SET: u16 = 0x0001;
    pub const FW_VERSION: u16 = 0x0003;
    // firmware update (numbers as fwupd has them)
    pub const DFU_CONTROL: u16 = 0x00C1;
    pub const DFU_CONTROL_SIGNED: u16 = 0x00C2;
    pub const DFU_CONTROL_BOLT: u16 = 0x00C3;
    pub const DFU: u16 = 0x00D0;
    pub const RDFU: u16 = 0x00D1;
    pub const NAME: u16 = 0x0005;
    pub const BATTERY_STATUS: u16 = 0x1000;
    pub const BATTERY_VOLTAGE: u16 = 0x1001;
    pub const UNIFIED_BATTERY: u16 = 0x1004;
    pub const REPROG_V4: u16 = 0x1B04;
    pub const ADC_MEASUREMENT: u16 = 0x1F20;
    pub const ADJUSTABLE_DPI: u16 = 0x2201;
    pub const REPORT_RATE: u16 = 0x8060;
    pub const EXT_REPORT_RATE: u16 = 0x8061;
    pub const COLOR_LED_EFFECTS: u16 = 0x8070;
    pub const RGB_EFFECTS: u16 = 0x8071;
    pub const ONBOARD_PROFILES: u16 = 0x8100;
    pub const SIDETONE: u16 = 0x8300;
    pub const EQUALIZER: u16 = 0x8310;
}

pub fn feature_name(id: u16) -> &'static str {
    match id {
        0x0000 => "Root",
        0x0001 => "FeatureSet",
        0x0002 => "FeatureInfo",
        0x0003 => "FirmwareInfo",
        0x0005 => "DeviceName",
        0x0007 => "FriendlyName",
        0x0020 => "ConfigChange",
        0x0021 => "UniqueId",
        0x00C1 => "DfuControl",
        0x00C2 => "DfuControlSigned",
        0x00C3 => "DfuControlBolt",
        0x00D0 => "Dfu",
        0x00D1 => "Rdfu",
        0x1000 => "BatteryStatus",
        0x1001 => "BatteryVoltage",
        0x1004 => "UnifiedBattery",
        0x1300 => "LedControl",
        0x1802 => "DeviceReset",
        0x1803 => "GpioAccess",
        0x1805 => "OobState",
        0x1806 => "DeviceProperties",
        0x1814 => "ChangeHost",
        0x1815 => "HostsInfo",
        0x18A1 => "LedTest",
        0x1B04 => "ReprogControlsV4",
        0x1D4B => "WirelessStatus",
        0x1DF3 => "EquadDebug",
        0x1E00 => "HiddenFeatures",
        0x1EB0 => "TdeAccess",
        0x1F20 => "AdcMeasurement",
        0x2201 => "AdjustableDpi",
        0x2202 => "ExtAdjustableDpi",
        0x2250 => "AnalysisMode",
        0x8010 => "GKeys",
        0x8020 => "MKeys",
        0x8030 => "MacroRecord",
        0x8040 => "Brightness",
        0x8060 => "ReportRate",
        0x8061 => "ExtReportRate",
        0x8070 => "ColorLedEffects",
        0x8071 => "RgbEffects",
        0x8080 => "PerKeyLighting",
        0x8081 => "PerKeyLightingV2",
        0x8090 => "ModeStatus",
        0x8100 => "OnboardProfiles",
        0x8110 => "MouseButtonSpy",
        0x8111 => "LatencyMonitoring",
        0x8300 => "Sidetone",
        0x8310 => "Equalizer",
        0x8320 => "HeadsetOut",
        _ => "?",
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Error {
    Timeout,
    Io,
    /// HID++ 2.0 error code (1 unknown, 2 invalid argument, 3 out of range,
    /// 4 hardware error, 5 internal, 6 invalid feature index, 7 invalid function,
    /// 8 busy, 9 unsupported)
    Proto(u8),
    /// HID++ 1.0 error from a receiver: usually "device not connected".
    Receiver(u8),
}

pub type Res<T> = Result<T, Error>;

/// One 0x0003 getFwInfo reply as text: "MPM 22.02.B0015".
fn entity_text(r: &[u8; 16]) -> String {
    let prefix: String = r[1..4].iter().filter(|c| c.is_ascii_graphic()).map(|&c| c as char).collect();
    let build = u16::from_be_bytes([r[6], r[7]]);
    format!("{} {:02X}.{:02X}.B{:04X}", prefix, r[4], r[5], build)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Battery {
    pub pct: u8,
    pub charging: bool,
    pub full: bool,
    pub mv: u16,
}

/// How a device takes firmware updates, as far as it says without anything
/// being changed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Dfu {
    #[default]
    None,
    /// runs its firmware and can switch itself to update mode through this
    /// feature (0x00C1 unsigned, 0x00C2 signed, 0x00C3 Bolt); `ready` is false
    /// when it says update mode isn't available right now
    Control { feature: u16, ready: bool },
    /// sits in its bootloader (update mode), waiting for an image
    Bootloader,
    /// takes the image while running (0x00D1); Stipple doesn't speak it
    Rdfu,
}

/// What feature 0x0003 says about a device's firmware.
#[derive(Debug, Clone, Default)]
pub struct FwInfo {
    pub bootloader: String,
    /// index of the running firmware in the 0x0003 list; a .dfu image names
    /// the entity it replaces in its first byte
    pub app_entity: Option<u8>,
    /// product IDs per transport (wireless, cable), from 0x0003 getDeviceInfo
    pub models: Vec<u16>,
    pub dfu: Dfu,
}

#[derive(Debug, Clone, Default)]
pub struct DpiInfo {
    pub min: u16,
    pub max: u16,
    pub step: u16,
    pub list: Vec<u16>,
    pub current: u16,
    pub default: u16,
}

pub struct Hidpp {
    pub link: Link,
    pub idx: u8,
    feats: Vec<(u16, u8, u8)>, // id, index, version; index 0 = absent
    /// software id in requests; answers carry it back, so two users of one
    /// device (the drivers and a device report) never take each other's
    pub sw: u8,
}

impl Hidpp {
    pub fn new(link: Link, idx: u8) -> Self {
        Hidpp { link, idx, feats: Vec::new(), sw: SW_ID }
    }

    pub fn request(&self, fidx: u8, func: u8, params: &[u8]) -> Res<[u8; 16]> {
        self.request_t(fidx, func, params, Duration::from_millis(600))
    }

    pub fn request_t(&self, fidx: u8, func: u8, params: &[u8], t: Duration) -> Res<[u8; 16]> {
        let mut msg = [0u8; 20];
        msg[0] = LONG;
        msg[1] = self.idx;
        msg[2] = fidx;
        msg[3] = (func << 4) | (self.sw & 0x0F);
        let n = params.len().min(16);
        msg[4..4 + n].copy_from_slice(&params[..n]);
        if !self.link.write(&msg) {
            return Err(Error::Io);
        }
        let fs = msg[3];
        let idx = self.idx;
        let r = self.link.wait(t, |r| {
            r.len() >= 6
                && (r[0] == 0x10 || r[0] == 0x11 || r[0] == 0x12)
                && r[1] == idx
                && ((r[2] == fidx && r[3] == fs)
                    || (r[2] == 0xFF && r[3] == fidx && r[4] == fs)
                    || (r[0] == 0x10 && r[2] == 0x8F && r[3] == fidx && r[4] == fs))
        });
        let r = match r {
            Some(r) => r,
            None => return Err(if self.link.dead.get() { Error::Io } else { Error::Timeout }),
        };
        if r[2] == 0xFF {
            return Err(Error::Proto(r[5]));
        }
        if r[2] == 0x8F {
            return Err(Error::Receiver(r[5]));
        }
        let mut out = [0u8; 16];
        let m = (r.len() - 4).min(16);
        out[..m].copy_from_slice(&r[4..4 + m]);
        Ok(out)
    }

    /// Protocol version via Root.ping, (major, minor). Also tells whether a
    /// receiver slot is occupied by a powered-on device.
    pub fn ping(&self) -> Res<(u8, u8)> {
        let r = self.request_t(0, 1, &[0, 0, 0x5A], Duration::from_millis(400))?;
        Ok((r[0], r[1]))
    }

    /// Index of a feature, 0 if the device doesn't have it. Cached.
    pub fn feature(&mut self, id: u16) -> Res<u8> {
        if id == 0 {
            return Ok(0);
        }
        if let Some(f) = self.feats.iter().find(|f| f.0 == id) {
            return Ok(f.1);
        }
        let r = self.request(0, 0, &[(id >> 8) as u8, id as u8])?;
        self.feats.push((id, r[0], r[2]));
        Ok(r[0])
    }

    /// Drop the cached feature indices. A wireless headset's dongle can answer
    /// lookups itself while the headset is off or still connecting (index 0,
    /// "absent"); kept, that answer would hide the battery and lighting for good.
    pub fn forget(&mut self) {
        self.feats.clear();
    }

    /// Index of a feature if it has been looked up, else 0. Sends nothing.
    pub fn cached(&self, id: u16) -> u8 {
        self.feats.iter().find(|f| f.0 == id).map(|f| f.1).unwrap_or(0)
    }

    pub fn has(&mut self, id: u16) -> bool {
        matches!(self.feature(id), Ok(i) if i != 0)
    }

    pub fn version_of(&self, id: u16) -> u8 {
        self.feats.iter().find(|f| f.0 == id).map(|f| f.2).unwrap_or(0)
    }

    /// Call function `func` of feature `id`.
    pub fn call(&mut self, id: u16, func: u8, params: &[u8]) -> Res<[u8; 16]> {
        let i = self.feature(id)?;
        if i == 0 {
            return Err(Error::Proto(6));
        }
        self.request(i, func, params)
    }

    /// Full feature table: (id, index, type flags, version).
    pub fn all_features(&mut self) -> Res<Vec<(u16, u8, u8, u8)>> {
        let fs = self.feature(feat::FEATURE_SET)?;
        if fs == 0 {
            return Ok(vec![]);
        }
        let n = self.request(fs, 0, &[])?[0];
        let mut v = vec![(0u16, 0u8, 0u8, 0u8)];
        for i in 1..=n {
            let r = self.request(fs, 1, &[i])?;
            v.push((u16::from_be_bytes([r[0], r[1]]), i, r[2], r[3]));
        }
        Ok(v)
    }

    pub fn name(&mut self) -> Res<String> {
        let len = self.call(feat::NAME, 0, &[])?[0] as usize;
        let mut s = Vec::new();
        while s.len() < len.min(64) {
            let r = self.call(feat::NAME, 1, &[s.len() as u8])?;
            for &b in r.iter() {
                if s.len() < len {
                    s.push(b);
                }
            }
        }
        Ok(String::from_utf8_lossy(&s).trim_end_matches('\0').trim().to_string())
    }

    /// Firmware entities as text, e.g. "MPM 12.01.B0012". Type 0 = main app.
    pub fn firmware(&mut self) -> Res<Vec<(u8, String)>> {
        let n = self.call(feat::FW_VERSION, 0, &[])?[0];
        self.link.redact_last(5..9); // the unit ID stays out of recordings
        let mut v = Vec::new();
        for e in 0..n.min(8) {
            let r = self.call(feat::FW_VERSION, 1, &[e])?;
            v.push((r[0], entity_text(&r)));
        }
        Ok(v)
    }

    /// Bootloader, running firmware entity, product IDs and update mode.
    /// Only reads: 0x0003 functions 0 and 1, and getDfuControl (function 0
    /// of the DfuControl feature, which fwupd also reads on every probe).
    pub fn fw_info(&mut self) -> Res<FwInfo> {
        let r = self.call(feat::FW_VERSION, 0, &[])?;
        self.link.redact_last(5..9);
        let n = r[0];
        let models = (0..3).map(|i| u16::from_be_bytes([r[7 + 2 * i], r[8 + 2 * i]])).filter(|&m| m != 0).collect();
        let mut info = FwInfo { models, ..Default::default() };
        for e in 0..n.min(8) {
            let r = self.call(feat::FW_VERSION, 1, &[e])?;
            match r[0] {
                // type 0 is a firmware image; bit 0 of byte 8 marks the one running
                0 if info.app_entity.is_none() || r[8] & 1 != 0 => info.app_entity = Some(e),
                1 => info.bootloader = entity_text(&r),
                _ => {}
            }
        }
        info.dfu = if self.has(feat::DFU) {
            Dfu::Bootloader
        } else if self.has(feat::RDFU) {
            Dfu::Rdfu
        } else if let Some(&f) = [feat::DFU_CONTROL_BOLT, feat::DFU_CONTROL_SIGNED, feat::DFU_CONTROL].iter().find(|&&f| self.has(f)) {
            // byte 2 bit 0 set: update mode not available now (as fwupd reads it)
            let ready = f == feat::DFU_CONTROL || self.call(f, 0, &[]).is_ok_and(|r| r[2] & 1 == 0);
            Dfu::Control { feature: f, ready }
        } else {
            Dfu::None
        };
        Ok(info)
    }

    pub fn battery(&mut self) -> Res<Battery> {
        // a lookup that fails is an error, not "this device has no battery"
        if self.feature(feat::UNIFIED_BATTERY)? != 0 {
            let r = self.call(feat::UNIFIED_BATTERY, 1, &[])?;
            return Ok(Battery { pct: r[0].min(100), charging: matches!(r[2], 1 | 2), full: r[2] == 3, mv: 0 });
        }
        if self.feature(feat::BATTERY_STATUS)? != 0 {
            let r = self.call(feat::BATTERY_STATUS, 0, &[])?;
            return Ok(Battery { pct: r[0].min(100), charging: matches!(r[2], 1 | 2 | 4), full: r[2] == 3, mv: 0 });
        }
        if self.feature(feat::BATTERY_VOLTAGE)? != 0 {
            let r = self.call(feat::BATTERY_VOLTAGE, 0, &[])?;
            let mv = u16::from_be_bytes([r[0], r[1]]);
            let charging = r[2] & 0x80 != 0 && r[2] & 0x07 == 0;
            let full = r[2] & 0x80 != 0 && r[2] & 0x07 == 1;
            return Ok(Battery { pct: volt_to_pct(mv), charging, full, mv });
        }
        if self.feature(feat::ADC_MEASUREMENT)? != 0 {
            let r = self.call(feat::ADC_MEASUREMENT, 0, &[])?;
            let mv = u16::from_be_bytes([r[0], r[1]]);
            let flags = r[2];
            return Ok(Battery { pct: volt_to_pct(mv), charging: flags & 0x03 == 0x03, full: flags & 0x07 == 0x07, mv });
        }
        Err(Error::Proto(9))
    }

    pub fn dpi(&mut self) -> Res<DpiInfo> {
        let r = self.call(feat::ADJUSTABLE_DPI, 1, &[0])?;
        let mut words: Vec<u16> = Vec::new();
        let mut buf = r;
        let mut page = 0u8;
        // The list continues on the next "page" while it doesn't hit a 0.
        loop {
            let start = if page == 0 { 1 } else { 1 };
            let mut ended = false;
            let mut i = start;
            while i + 1 < 16 {
                let w = u16::from_be_bytes([buf[i], buf[i + 1]]);
                if w == 0 {
                    ended = true;
                    break;
                }
                words.push(w);
                i += 2;
            }
            page += 1;
            if ended || page > 4 {
                break;
            }
            buf = self.call(feat::ADJUSTABLE_DPI, 1, &[page])?;
        }
        let mut info = DpiInfo::default();
        let mut i = 0;
        while i < words.len() {
            let w = words[i];
            if w >= 0xE000 && i > 0 && i + 1 < words.len() {
                info.min = words[i - 1];
                info.step = w & 0x1FFF;
                info.max = words[i + 1];
                i += 2;
                continue;
            }
            info.list.push(w);
            i += 1;
        }
        if info.step == 0 && !info.list.is_empty() {
            info.min = *info.list.iter().min().unwrap();
            info.max = *info.list.iter().max().unwrap();
        } else {
            info.list.clear();
        }
        let c = self.call(feat::ADJUSTABLE_DPI, 2, &[0])?;
        info.current = u16::from_be_bytes([c[1], c[2]]);
        info.default = u16::from_be_bytes([c[3], c[4]]);
        Ok(info)
    }

    pub fn set_dpi(&mut self, dpi: u16) -> Res<()> {
        self.call(feat::ADJUSTABLE_DPI, 3, &[0, (dpi >> 8) as u8, dpi as u8]).map(|_| ())
    }

    /// (supported intervals in ms, current interval in ms)
    pub fn report_rate(&mut self) -> Res<(Vec<u8>, u8)> {
        let list = self.call(feat::REPORT_RATE, 0, &[])?[0];
        let cur = self.call(feat::REPORT_RATE, 1, &[])?[0];
        let v = (0..8).filter(|b| list & (1 << b) != 0).map(|b| b + 1).collect();
        Ok((v, cur))
    }

    pub fn set_report_rate(&mut self, ms: u8) -> Res<()> {
        self.call(feat::REPORT_RATE, 2, &[ms]).map(|_| ())
    }

    /// 1 = onboard (mouse uses its stored profile), 2 = host (software in charge)
    pub fn onboard_mode(&mut self) -> Res<u8> {
        Ok(self.call(feat::ONBOARD_PROFILES, 2, &[])?[0])
    }

    pub fn set_onboard_mode(&mut self, mode: u8) -> Res<()> {
        self.call(feat::ONBOARD_PROFILES, 1, &[mode]).map(|_| ())
    }

    /// Size in bytes of one sector of the onboard memory (0x8100 getInfo).
    pub fn sector_size(&mut self) -> Res<usize> {
        let r = self.call(feat::ONBOARD_PROFILES, 0, &[])?;
        Ok(u16::from_be_bytes([r[7], r[8]]) as usize)
    }

    /// One whole sector, 16 bytes at a time; the last read ends at the
    /// sector's end, because the device refuses reads past it.
    pub fn read_sector(&mut self, sec: u16, size: usize) -> Res<Vec<u8>> {
        if size < 16 {
            return Err(Error::Proto(2));
        }
        let mut out = vec![0u8; size];
        let mut off = 0;
        while off < size {
            let at = off.min(size - 16);
            let r = self.call(feat::ONBOARD_PROFILES, 5, &[(sec >> 8) as u8, sec as u8, (at >> 8) as u8, at as u8])?;
            out[at..at + 16].copy_from_slice(&r);
            off = at + 16;
        }
        Ok(out)
    }

    /// Write a whole sector: memoryAddrWrite, 16-byte memoryWrites, then
    /// memoryWriteEnd. The caller sets the CRC in the last two bytes.
    pub fn write_sector(&mut self, sec: u16, data: &[u8]) -> Res<()> {
        let n = data.len();
        self.call(feat::ONBOARD_PROFILES, 6, &[(sec >> 8) as u8, sec as u8, 0, 0, (n >> 8) as u8, n as u8])?;
        for c in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..c.len()].copy_from_slice(c);
            self.call(feat::ONBOARD_PROFILES, 7, &b)?;
        }
        self.call(feat::ONBOARD_PROFILES, 8, &[]).map(|_| ())
    }

    pub fn sidetone(&mut self) -> Res<u8> {
        Ok(self.call(feat::SIDETONE, 0, &[])?[0])
    }

    pub fn set_sidetone(&mut self, v: u8) -> Res<()> {
        self.call(feat::SIDETONE, 1, &[v.min(100)]).map(|_| ())
    }

    /// 0x8070: zone count
    pub fn led_zone_count(&mut self) -> Res<u8> {
        Ok(self.call(feat::COLOR_LED_EFFECTS, 0, &[])?[0])
    }

    /// 0x8070 setZoneEffect. `effect`: 0 off, 1 fixed, 2 cycle (period ms),
    /// 3 breathe (period ms, brightness %).
    pub fn set_zone_effect(&mut self, zone: u8, effect: u8, rgb: [u8; 3], period: u16, bright: u8) -> Res<()> {
        let mut p = [0u8; 16];
        p[0] = zone;
        p[1] = effect;
        match effect {
            1 => {
                p[2..5].copy_from_slice(&rgb);
            }
            2 => {
                // cycle: [6..7] period, [8] brightness
                p[7] = (period >> 8) as u8;
                p[8] = period as u8;
                p[9] = bright;
            }
            3 => {
                p[2..5].copy_from_slice(&rgb);
                p[5] = (period >> 8) as u8;
                p[6] = period as u8;
                p[7] = 0; // waveform: default
                p[8] = bright;
            }
            _ => {}
        }
        p[12] = 1; // persist in RAM (0 = volatile flash write not used)
        self.call(feat::COLOR_LED_EFFECTS, 3, &p).map(|_| ())
    }

    /// 0x1B04: controls as (cid, flags, additional flags)
    pub fn controls(&mut self) -> Res<Vec<(u16, u8, u8)>> {
        let n = self.call(feat::REPROG_V4, 0, &[])?[0];
        let mut v = Vec::new();
        for i in 0..n.min(32) {
            let r = self.call(feat::REPROG_V4, 1, &[i])?;
            v.push((u16::from_be_bytes([r[0], r[1]]), r[4], r[8]));
        }
        Ok(v)
    }

    pub fn divert(&mut self, cid: u16, on: bool) -> Res<()> {
        let flags = if on { 0x03 } else { 0x02 };
        self.call(feat::REPROG_V4, 3, &[(cid >> 8) as u8, cid as u8, flags, 0, 0]).map(|_| ())
    }
}

/// Li-ion voltage to remaining charge, the same curve Logitech's own tools use.
pub fn volt_to_pct(mv: u16) -> u8 {
    const T: [(u16, u8); 13] = [
        (4186, 100), (4067, 90), (3989, 80), (3922, 70), (3859, 60), (3811, 50), (3778, 40),
        (3751, 30), (3717, 20), (3671, 10), (3646, 5), (3579, 2), (3500, 0),
    ];
    if mv >= T[0].0 {
        return 100;
    }
    for w in T.windows(2) {
        let (hi, lo) = (w[0], w[1]);
        if mv >= lo.0 {
            let f = (mv - lo.0) as f32 / (hi.0 - lo.0) as f32;
            return (lo.1 as f32 + f * (hi.1 - lo.1) as f32).round() as u8;
        }
    }
    0
}

/// CRC-16/CCITT (polynomial 0x1021, start 0xFFFF), which closes every sector
/// of the onboard memory, big endian.
pub fn crc_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

/// Whether a sector read from the onboard memory ends in its own CRC.
pub fn sector_ok(s: &[u8]) -> bool {
    s.len() > 2 && crc_ccitt(&s[..s.len() - 2]) == u16::from_be_bytes([s[s.len() - 2], s[s.len() - 1]])
}

#[cfg(test)]
mod crc_tests {
    #[test]
    fn ccitt_check_value() {
        assert_eq!(super::crc_ccitt(b"123456789"), 0x29B1);
    }
}
