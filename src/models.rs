//! Printer model profiles: the per-model codes needed to read and reset the
//! waste ink pad counters.
//!
//! Sources (public, open-source research, checked 2026-12-12):
//! * the reinkpy model database (`epson.toml`): read key, write key and the
//!   cells to reset for each model group;
//! * epson_print_conf: the same keys/cells plus the "divider" that turns a raw
//!   counter into a percentage, and the 0x100 completion flag of the L3250
//!   family;
//! * epson-l3251-usb-reset / epson-usb: field reports of real resets on an
//!   L3250 (firmware XF26P8, Linux, USB) and L3251 units (Windows and Linux),
//!   where the 14-cell set below stayed at 0 across power cycles.
//!
//! Each profile says how strong its evidence is, and the window shows it.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Counter {
    /// Memory addresses, lowest byte first.
    pub addrs: Vec<u16>,
    /// Raw value / divider = percent full.
    pub divider: f64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Default)]
pub enum Evidence {
    /// The exact codes were used on real printers of this family with success.
    TestedOnPrinter,
    /// The codes come from the public model databases (two agree, or one lists it).
    #[default]
    Database,
    /// Typed in by the person.
    Mine,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Model {
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub read_key: [u8; 2],
    /// Eight-letter write key. Empty means this profile can only read.
    #[serde(default)]
    pub write_key: String,
    pub main_waste: Counter,
    #[serde(default)]
    pub borderless_waste: Option<Counter>,
    #[serde(default)]
    pub third_waste: Option<Counter>,
    /// (address, value) pairs written by "Reset to 0".
    #[serde(default)]
    pub reset: Vec<(u16, u8)>,
    /// (address, AND-mask) applied after the reset cells: clears a
    /// "pad full" flag bit without touching the other bits.
    #[serde(default)]
    pub commit_masks: Vec<(u16, u8)>,
    #[serde(default)]
    pub evidence: Evidence,
    /// Short note on where the codes come from, shown in the window.
    #[serde(default)]
    pub note: String,
    /// The percentage divider is an estimate (raw values are exact).
    #[serde(default)]
    pub percent_estimated: bool,
    /// Shown at the top as "common in the Philippines".
    #[serde(default)]
    pub priority: bool,
    #[serde(default)]
    pub custom: bool,
}

impl Model {
    pub fn can_write(&self) -> bool {
        self.write_key.len() == 8 && !self.reset.is_empty()
    }

    pub fn counters(&self) -> Vec<(&'static str, &Counter)> {
        let mut v = vec![("Main pad", &self.main_waste)];
        if let Some(c) = &self.borderless_waste {
            v.push(("Borderless pad", c));
        }
        if let Some(c) = &self.third_waste {
            v.push(("Third pad", c));
        }
        v
    }

    /// Every cell a reset may change (for the backup).
    pub fn touched_cells(&self) -> Vec<u16> {
        let mut v: Vec<u16> = self.reset.iter().map(|(a, _)| *a).collect();
        v.extend(self.commit_masks.iter().map(|(a, _)| *a));
        v.sort();
        v.dedup();
        v
    }

    /// Does a printer name like "EPSON L3250 Series" match this profile?
    pub fn matches(&self, printer_name: &str) -> bool {
        let hay = normalize(printer_name);
        std::iter::once(&self.name)
            .chain(self.aliases.iter())
            .any(|n| {
                let n = normalize(n);
                !n.trim().is_empty() && contains_word(&hay, &n)
            })
    }
}

fn normalize(s: &str) -> String {
    s.to_uppercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .replace("EPSON", " ")
        .replace("SERIES", " ")
}

/// "L3150" must match "L3150" but not "L31500".
fn contains_word(hay: &str, needle: &str) -> bool {
    let hay_c: String = hay.split_whitespace().collect::<Vec<_>>().join(" ");
    let needle_c: String = needle.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut start = 0;
    while let Some(pos) = hay_c[start..].find(&needle_c) {
        let a = start + pos;
        let b = a + needle_c.len();
        let before_ok = a == 0 || !hay_c.as_bytes()[a - 1].is_ascii_alphanumeric();
        let after_ok = b == hay_c.len() || !hay_c.as_bytes()[b].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = a + 1;
    }
    false
}

fn c(addrs: &[u16], divider: f64) -> Counter {
    Counter { addrs: addrs.to_vec(), divider }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// 2020+ tank printers (read key 0x364A): 14 cells. Reset of exactly this set
/// was reported working on a real L3250 and two L3251 units.
const SET_14: &[(u16, u8)] = &[
    (0x1C, 0), (0x34, 0), (0x35, 0), (0x36, 0x5E), (0x37, 0x5E), (0xFF, 0x5E),
    (0x2F, 0), (0x30, 0), (0x31, 0), (0x32, 0), (0x33, 0),
    (0xFC, 0), (0xFD, 0), (0xFE, 0),
];

/// 2017-2019 tank printers (L3110 / L3150 / L4160 ...): 10 cells.
const SET_10: &[(u16, u8)] = &[
    (0x1C, 0), (0x34, 0), (0x35, 0), (0x36, 0x5E), (0x37, 0x5E),
    (0x2F, 0), (0x30, 0), (0x31, 0), (0x32, 0), (0x33, 0),
];

/// Older L-series (L120, L360, L380, L405, L210 ...): 6 cells.
const SET_6: &[(u16, u8)] = &[(0x18, 0), (0x19, 0), (0x1C, 0), (0x1D, 0), (0x2E, 0x5E), (0x1E, 0)];

const NOTE_364A: &str = "Same codes as the L3250 group in both public databases. This exact reset was used on \
                         real L3250/L3251 printers (firmware XF26P8) and stayed at 0 after restarting.";

fn group_364a(name: &str, aliases: &[&str], priority: bool, evidence: Evidence, note: &str) -> Model {
    Model {
        name: name.into(),
        aliases: s(aliases),
        read_key: [0x4A, 0x36],
        write_key: "Maribaya".into(),
        main_waste: c(&[0x30, 0x31, 0x2F], 63.46),
        borderless_waste: Some(c(&[0x32, 0x33, 0x2F], 34.16)),
        third_waste: Some(c(&[0xFC, 0xFD, 0xFE], 13.0)),
        reset: SET_14.to_vec(),
        commit_masks: vec![],
        evidence,
        note: note.into(),
        percent_estimated: false,
        priority,
        custom: false,
    }
}

fn group_old(name: &str, aliases: &[&str], key: [u8; 2], wkey: &str, div: f64, est: bool, priority: bool, note: &str) -> Model {
    Model {
        name: name.into(),
        aliases: s(aliases),
        read_key: key,
        write_key: wkey.into(),
        main_waste: c(&[0x18, 0x19], div),
        borderless_waste: None,
        third_waste: None,
        reset: SET_6.to_vec(),
        commit_masks: vec![],
        evidence: Evidence::Database,
        note: note.into(),
        percent_estimated: est,
        priority,
        custom: false,
    }
}

fn group_2017(name: &str, aliases: &[&str], key: [u8; 2], wkey: &str, main: f64, border: f64) -> Model {
    Model {
        name: name.into(),
        aliases: s(aliases),
        read_key: key,
        write_key: wkey.into(),
        main_waste: c(&[0x30, 0x31, 0x2F], main),
        borderless_waste: Some(c(&[0x32, 0x33, 0x2F], border)),
        third_waste: None,
        reset: SET_10.to_vec(),
        commit_masks: vec![],
        evidence: Evidence::Database,
        note: "Both public databases list the same codes for this model group.".into(),
        percent_estimated: false,
        priority: false,
        custom: false,
    }
}

pub fn built_in() -> Vec<Model> {
    let mut l3250 = group_364a(
        "L3250",
        &[
            "L3251", "L3253", "L3255", "L3256", "L3257", "L3258", "L3259", "L3260", "L3261", "L3263", "L3265",
            "L3266", "L3267", "L3268", "L3269", "L3270", "L3271", "L3273", "L3275", "L3276", "L3278", "L3280",
            "L3286", "ET-2800", "ET-2801", "ET-2803", "ET-2805", "ET-2810", "ET-2811", "ET-2812", "ET-2813",
            "ET-2814", "ET-2815", "ET-2816", "ET-2818", "ET-2820", "ET-2821", "ET-2826",
        ],
        true,
        Evidence::TestedOnPrinter,
        "Tested on real printers: an L3250 and two L3251 (firmware XF26P8) were reset with exactly these \
         codes and stayed at 0 after restarting. Also clears the \"pad full\" flag bit, as measured on an \
         ET-2814 (the same printer sold in the US).",
    );
    l3250.commit_masks = vec![(0x100, 0xFE)];

    vec![
        // ---- common in the Philippines (asked for first) ----
        group_old(
            "L120",
            &[],
            [0x92, 0x03],
            "Rudbecia",
            62.07,
            true,
            true,
            "Codes from the reinkpy public database (L120 entry). Not yet tested on a real unit. The % is an \
             estimate; the raw numbers are exact.",
        ),
        group_364a(
            "L3210",
            &[
                "L3200", "L3201", "L3203", "L3205", "L3206", "L3207", "L3208", "L3209", "L3211", "L3213", "L3215",
                "L3216", "L3217", "L3218", "L3219", "L3230", "L3231", "L3233", "L3235", "L3236", "L3238", "ET-2400",
                "ET-2401", "ET-2403", "ET-2405", "ET-1810", "ET-1811", "ET-1812", "ET-1816",
            ],
            true,
            Evidence::Database,
            NOTE_364A,
        ),
        l3250,
        group_364a(
            "L5290",
            &["L5296", "L5298", "L5310", "L5316", "L5318", "ET-4800"],
            true,
            Evidence::Database,
            NOTE_364A,
        ),
        // ---- other models sold in the Philippines ----
        group_364a(
            "L1210",
            &["L1216", "L1218", "L1219", "L1250", "L1256", "L1258", "L1259", "L1230", "L1270"],
            false,
            Evidence::Database,
            NOTE_364A,
        ),
        {
            let mut m = group_364a("L4260", &["L4266", "L4268"], false, Evidence::Database, "");
            m.write_key = "Arantifo".into();
            m.main_waste.divider = 109.13;
            m.borderless_waste = Some(c(&[0x32, 0x33, 0x2F], 16.31));
            m.percent_estimated = true;
            m.note = "Codes from the reinkpy public database (L4260 entry). The % uses the L4160 divider, so it is \
                      an estimate."
                .into();
            m
        },
        group_2017(
            "L3110",
            &["L3100", "L3101", "L3104", "L3105", "L3106", "L3108", "L3111", "L3114", "L3115", "L3116", "L3117", "L3118",
              "L3119", "L1110", "L1118", "L1119", "ET-1110", "ET-2710", "ET-2711"],
            [0x97, 0x07],
            "Maribaya",
            63.46,
            34.16,
        ),
        group_2017(
            "L3150",
            &["L3151", "L3152", "L3153", "L3156", "L3158", "L3160", "L3161", "L3163", "L3165", "L3166", "L3168",
              "ET-2714", "ET-2720", "ET-2721", "ET-2723", "ET-2725", "ET-2726", "ET-4700"],
            [0x97, 0x07],
            "Maribaya",
            63.46,
            34.16,
        ),
        group_2017("L5190", &["L5196", "L5198"], [0x97, 0x07], "Maribaya", 63.46, 34.16),
        group_2017(
            "L4160",
            &["L4150", "L4152", "L4154", "L4156", "L4158", "L4162", "L4164", "L4166", "L4168", "ET-2700", "ET-2750"],
            [0x49, 0x08],
            "Arantifo",
            109.13,
            16.31,
        ),
        group_old(
            "L360",
            &["L130", "L220", "L310", "L365", "L366", "L565"],
            [0x82, 0x02],
            "Gerbera*",
            62.07,
            false,
            false,
            "Both public databases list the same codes for this model group.",
        ),
        group_old(
            "L380",
            &["L385", "L395", "L485", "L495", "ET-2600", "ET-2650"],
            [0x10, 0x08],
            "Sinabung",
            62.06,
            false,
            false,
            "Both public databases list the same codes for this model group.",
        ),
        group_old("L405", &[], [0x95, 0x03], "Maninjau", 62.07, false, false, "Both public databases list the same codes for this model."),
        group_old(
            "L210",
            &[],
            [0x41, 0x09],
            "Wakatobi",
            65.0,
            true,
            false,
            "Codes from the reinkpy public database (L210 entry). The % uses the L355 divider, so it is an estimate.",
        ),
    ]
}

/// Models people ask about that no public source has codes for yet.
pub const NO_CODES_YET: &[&str] = &["L121"];

/// Parse "48=0, 49=0, 54=94" into address/value pairs.
pub fn parse_pairs(text: &str) -> Result<Vec<(u16, u8)>, String> {
    let mut out = Vec::new();
    for part in text.split([',', ';', '\n']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (a, v) = part
            .split_once('=')
            .ok_or_else(|| format!("\"{part}\" should look like address=value"))?;
        let a = parse_num(a).ok_or_else(|| format!("\"{a}\" is not an address"))?;
        let v = parse_num(v).ok_or_else(|| format!("\"{v}\" is not a value"))?;
        if a > 0xffff || v > 0xff {
            return Err(format!("\"{part}\" is out of range"));
        }
        out.push((a as u16, v as u8));
    }
    Ok(out)
}

/// Parse "48, 49, 47" into addresses.
pub fn parse_list(text: &str) -> Result<Vec<u16>, String> {
    let mut out = Vec::new();
    for part in text.split([',', ';', ' ']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let a = parse_num(part).filter(|a| *a <= 0xffff).ok_or_else(|| format!("\"{part}\" is not an address"))?;
        out.push(a as u16);
    }
    Ok(out)
}

pub fn parse_num(s: &str) -> Option<u32> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(h, 16).ok()
    } else {
        s.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn find(n: &str) -> Model {
        built_in().into_iter().find(|m| m.matches(n)).unwrap()
    }
    #[test]
    fn matching() {
        assert_eq!(find("EPSON L3250 Series").name, "L3250");
        assert_eq!(find("L3256").name, "L3250");
        assert_eq!(find("EPSON L3210 Series").name, "L3210");
        assert_eq!(find("L5290 Series").name, "L5290");
        assert_eq!(find("EPSON L120 Series").name, "L120");
        assert_eq!(find("EPSON L3110 Series").name, "L3110");
        assert!(!built_in().iter().any(|m| m.matches("EPSON L121 Series")));
        assert!(!built_in().iter().any(|m| m.matches("EPSON L31500")));
    }
    #[test]
    fn verified_l3250_set() {
        // Decimal form used by epson_print_conf's ET-2812 profile.
        let m = find("L3250");
        let mut got: Vec<(u16, u8)> = m.reset.clone();
        got.sort();
        let mut want = vec![
            (48, 0), (49, 0), (47, 0), (52, 0), (53, 0), (54, 94), (50, 0), (51, 0), (55, 94), (28, 0),
            (252, 0), (253, 0), (254, 0), (255, 94),
        ];
        want.sort();
        assert_eq!(got, want);
        assert_eq!(m.read_key, [74, 54]);
    }
    #[test]
    fn pairs() {
        assert_eq!(parse_pairs("48=0, 0x36=94").unwrap(), vec![(48, 0), (54, 94)]);
    }
}
