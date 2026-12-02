//! QMK keycodes (v0.19+ numbering, which VIA protocol 12 uses): short keycap
//! labels and the groups shown in the key picker.

const BASIC: [&str; 0xE8] = {
    let mut t = [""; 0xE8];
    let letters = ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z"];
    let mut i = 0;
    while i < 26 {
        t[4 + i] = letters[i];
        i += 1;
    }
    let digits = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
    i = 0;
    while i < 10 {
        t[0x1E + i] = digits[i];
        i += 1;
    }
    t[0x28] = "Enter";
    t[0x29] = "Esc";
    t[0x2A] = "Bksp";
    t[0x2B] = "Tab";
    t[0x2C] = "Space";
    t[0x2D] = "-";
    t[0x2E] = "=";
    t[0x2F] = "[";
    t[0x30] = "]";
    t[0x31] = "\\";
    t[0x32] = "#";
    t[0x33] = ";";
    t[0x34] = "'";
    t[0x35] = "`";
    t[0x36] = ",";
    t[0x37] = ".";
    t[0x38] = "/";
    t[0x39] = "Caps";
    let f = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];
    i = 0;
    while i < 12 {
        t[0x3A + i] = f[i];
        i += 1;
    }
    t[0x46] = "PrtSc";
    t[0x47] = "ScrLk";
    t[0x48] = "Pause";
    t[0x49] = "Ins";
    t[0x4A] = "Home";
    t[0x4B] = "PgUp";
    t[0x4C] = "Del";
    t[0x4D] = "End";
    t[0x4E] = "PgDn";
    t[0x4F] = "→";
    t[0x50] = "←";
    t[0x51] = "↓";
    t[0x52] = "↑";
    t[0x53] = "Num";
    t[0x54] = "/";
    t[0x55] = "*";
    t[0x56] = "-";
    t[0x57] = "+";
    t[0x58] = "Ent";
    let np = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
    i = 0;
    while i < 10 {
        t[0x59 + i] = np[i];
        i += 1;
    }
    t[0x63] = ".";
    t[0x64] = "\\";
    t[0x65] = "Menu";
    t[0x67] = "=";
    let f2 = ["F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24"];
    i = 0;
    while i < 12 {
        t[0x68 + i] = f2[i];
        i += 1;
    }
    t[0xA5] = "Power";
    t[0xA6] = "Sleep";
    t[0xA7] = "Wake";
    t[0xA8] = "Mute";
    t[0xA9] = "Vol+";
    t[0xAA] = "Vol−";
    t[0xAB] = "▶▶";
    t[0xAC] = "◀◀";
    t[0xAD] = "Stop";
    t[0xAE] = "▶‖";
    t[0xAF] = "Media";
    t[0xB0] = "Eject";
    t[0xB1] = "Mail";
    t[0xB2] = "Calc";
    t[0xB3] = "My PC";
    t[0xB4] = "Search";
    t[0xB5] = "WWW";
    t[0xB6] = "Back";
    t[0xB7] = "Fwd";
    t[0xB8] = "Stop";
    t[0xB9] = "Reload";
    t[0xBA] = "Fav";
    t[0xBB] = "FF";
    t[0xBC] = "Rew";
    t[0xBD] = "Bri+";
    t[0xBE] = "Bri−";
    t[0xBF] = "Ctl Pnl";
    t[0xC0] = "Assist";
    t[0xC1] = "Mission";
    t[0xC2] = "Launch";
    t[0xE0] = "Ctrl";
    t[0xE1] = "Shift";
    t[0xE2] = "Alt";
    t[0xE3] = "Win";
    t[0xE4] = "Ctrl";
    t[0xE5] = "Shift";
    t[0xE6] = "Alt";
    t[0xE7] = "Win";
    t
};

pub const TRANSPARENT: u16 = 0x0001;

/// Short keycap label. Unknown codes show as hex.
pub fn label(kc: u16) -> String {
    match kc {
        0x0000 => return String::new(),
        0x0001 => return "▽".into(),
        _ => {}
    }
    if (kc as usize) < BASIC.len() {
        let s = BASIC[kc as usize];
        if !s.is_empty() {
            return s.into();
        }
    }
    match kc {
        0x0100..=0x1FFF => {
            let m = (kc >> 8) & 0x1F;
            let mut s = String::new();
            if m & 0x01 != 0 {
                s.push('C');
            }
            if m & 0x02 != 0 {
                s.push('S');
            }
            if m & 0x04 != 0 {
                s.push('A');
            }
            if m & 0x08 != 0 {
                s.push('W');
            }
            format!("{s}+{}", label(kc & 0xFF))
        }
        0x2000..=0x3FFF => format!("MT {}", label(kc & 0xFF)),
        0x4000..=0x4FFF => format!("LT{} {}", (kc >> 8) & 0xF, label(kc & 0xFF)),
        0x5200..=0x521F => format!("TO {}", kc & 0x1F),
        0x5220..=0x523F => format!("Fn {}", kc & 0x1F),
        0x5240..=0x525F => format!("DF {}", kc & 0x1F),
        0x5260..=0x527F => format!("TG {}", kc & 0x1F),
        0x5280..=0x529F => format!("OSL {}", kc & 0x1F),
        0x52C0..=0x52DF => format!("TT {}", kc & 0x1F),
        0x7700..=0x777F => format!("M{}", kc & 0x7F),
        0x7802 => "BL".into(),
        0x7820 => "RGB".into(),
        0x7821 => "RGB→".into(),
        0x7822 => "RGB←".into(),
        0x7823 => "Hue+".into(),
        0x7824 => "Hue−".into(),
        0x7825 => "Sat+".into(),
        0x7826 => "Sat−".into(),
        0x7827 => "RGB+".into(),
        0x7828 => "RGB−".into(),
        0x7829 => "Spd+".into(),
        0x782A => "Spd−".into(),
        0x7C00 => "Boot".into(),
        0x7C01 => "Reboot".into(),
        0x7C02 => "Debug".into(),
        0x7C03 => "Clear".into(),
        0x7E00 => "Opt".into(),
        0x7E01 => "Opt".into(),
        0x7E02 => "Cmd".into(),
        0x7E03 => "Cmd".into(),
        0x7E04 => "Mission".into(),
        0x7E05 => "Launch".into(),
        0x7E06 => "Task".into(),
        0x7E07 => "Files".into(),
        0x7E08 => "Snap".into(),
        0x7E09 => "Cortana".into(),
        0x7E0A => "Siri".into(),
        0x7E00..=0x7E3F => format!("KB{}", kc - 0x7E00),
        0x7E40..=0x7E7F => format!("U{}", kc - 0x7E40),
        _ => format!("{kc:04X}"),
    }
}

/// Picker groups: (name, [(keycode, label)]).
pub fn groups() -> Vec<(&'static str, Vec<(u16, String)>)> {
    let b = |r: std::ops::RangeInclusive<u16>| -> Vec<(u16, String)> { r.map(|k| (k, label(k))).collect() };
    let mut basic = b(0x04..=0x27);
    basic.extend(b(0x28..=0x39));
    basic.extend([(0x64, "ISO \\".to_string())]);
    let mut fkeys = b(0x3A..=0x45);
    fkeys.extend(b(0x68..=0x73));
    let mut nav = b(0x46..=0x52);
    nav.push((0x65, "Menu".into()));
    let pad = b(0x53..=0x63);
    let mods: Vec<(u16, String)> = [
        (0xE0, "L Ctrl"), (0xE1, "L Shift"), (0xE2, "L Alt"), (0xE3, "L Win"),
        (0xE4, "R Ctrl"), (0xE5, "R Shift"), (0xE6, "R Alt"), (0xE7, "R Win"),
    ]
    .iter()
    .map(|&(k, s)| (k, s.to_string()))
    .collect();
    let media = [0xA8u16, 0xA9, 0xAA, 0xAE, 0xAB, 0xAC, 0xAD, 0xBB, 0xBC, 0xBD, 0xBE, 0xB2, 0xB1, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB9, 0xA6]
        .iter()
        .map(|&k| (k, label(k)))
        .collect();
    let mut layers: Vec<(u16, String)> = (1..4).map(|l| (0x5220 + l, format!("Fn {l}"))).collect();
    layers.extend((1..4).map(|l| (0x5260 + l, format!("TG {l}"))));
    layers.extend((0..4).map(|l| (0x5200 + l, format!("TO {l}"))));
    let light = b(0x7820..=0x782A);
    let mut special: Vec<(u16, String)> = vec![(0x0001, "▽ Pass".into()), (0x0000, "None".into())];
    special.extend((0..4).map(|m| (0x7700 + m, format!("Macro {m}"))));
    special.extend(b(0x7E04..=0x7E0A));
    vec![
        ("Basic", basic),
        ("F keys", fkeys),
        ("Navigation", nav),
        ("Numpad", pad),
        ("Modifiers", mods),
        ("Media", media),
        ("Layers", layers),
        ("Lighting", light),
        ("Special", special),
    ]
}
