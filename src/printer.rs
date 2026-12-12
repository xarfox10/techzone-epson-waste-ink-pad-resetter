//! Talking to a printer: identify it, read its status and memory, write memory.
//!
//! Command format ("EPSON-CTRL", the same bytes over USB and over the network):
//!   name (2 ASCII bytes) + payload length (2 bytes, little endian) + payload
//!   read cell : "||" 07 00  rk0 rk1 41 BE A0  lo hi
//!   write cell: "||" 10 00  rk0 rk1 42 BD 21  lo hi value  write-key (each byte +1)
//!   status    : "st" 01 00 01        -> "@BDC ST2" block (error 0x10 = pad full)
//!   identity  : "di" 01 00 01        -> "MDL:L3250 Series;"
//!   temp reset: "rw" 16 00 01 00 sha1(serial)
//! Replies: "EE:<addr 4 hex><value 2 hex>;" for reads, ":OK;" / ":NA;" for writes.

use crate::models::{Counter, Model};
use crate::snmp::{self, Snmp};
use crate::usb::UsbLink;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Device {
    Practice,
    Network { ip: String, name: String },
    Usb { path: String },
}

impl Device {
    pub fn label(&self) -> String {
        match self {
            Device::Practice => "Practice printer (pretend L3250)".into(),
            Device::Network { ip, name } if name.is_empty() => format!("Network printer at {ip}"),
            Device::Network { ip, name } => format!("{name} ({ip})"),
            Device::Usb { path } => crate::usb::short_name(path),
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            Device::Practice => "PRACTICE",
            Device::Network { .. } => "WI-FI / LAN",
            Device::Usb { .. } => "USB CABLE",
        }
    }
}

// ---------------------------------------------------------------- practice

/// The practice printer keeps its pretend memory between button presses.
pub type PracticeMemory = Arc<Mutex<HashMap<u16, u8>>>;

pub const PRACTICE_MODEL: &str = "L3250 Series";
const PRACTICE_SERIAL: &str = "X8HZ012345";

pub fn new_practice_memory() -> PracticeMemory {
    let mut m = HashMap::new();
    // Real values seen on a full L3251: 0x30=0xCC 0x31=0x18 -> 6348 = 100.0 %.
    for (a, v) in [
        (0x30u16, 0xCCu8), (0x31, 0x18), (0x2F, 0), (0x34, 0xCC), (0x35, 0x18), (0x36, 0x68), (0x37, 0x5E),
        (0x32, 0x34), (0x33, 0x08), (0xFC, 0x10), (0xFD, 0x02), (0xFE, 0), (0xFF, 0x68), (0x1C, 0x14),
        (0x100, 0x11),
    ] {
        m.insert(a, v);
    }
    Arc::new(Mutex::new(m))
}

fn practice_reply(mem: &PracticeMemory, cmd: &[u8]) -> Vec<u8> {
    let model = crate::models::built_in().into_iter().find(|m| m.name == "L3250").unwrap();
    let mut mem = mem.lock().unwrap();
    if cmd.starts_with(b"di") {
        return format!("@EJL ID\r\nMFG:EPSON;CMD:ESCPL2,BDC;MDL:{PRACTICE_MODEL};CLS:PRINTER;\r\n").into_bytes();
    }
    if cmd.starts_with(b"st") {
        let main = mem.get(&0x30).copied().unwrap_or(0) as u32 | (mem.get(&0x31).copied().unwrap_or(0) as u32) << 8;
        let full = main >= 6346 || mem.get(&0x100).copied().unwrap_or(0) & 1 == 1 && main > 0;
        let mut body = vec![0x01, 0x01, if full { 0x00 } else { 0x04 }];
        if full {
            body.extend_from_slice(&[0x02, 0x01, 0x10]);
        }
        body.extend_from_slice(&[0x40, PRACTICE_SERIAL.len() as u8]);
        body.extend_from_slice(PRACTICE_SERIAL.as_bytes());
        let mut out = b"\x00@BDC ST2\r\n".to_vec();
        out.extend_from_slice(&(body.len() as u16).to_le_bytes());
        out.extend(body);
        return out;
    }
    if cmd.starts_with(b"rw") {
        let want = rw_frame(PRACTICE_SERIAL);
        return if cmd == want.as_slice() { b"rw:01:OK;\x0c".to_vec() } else { b"rw:01:NA;\x0c".to_vec() };
    }
    if cmd.len() == 11 && cmd.starts_with(b"||") && cmd[4..9] == [model.read_key[0], model.read_key[1], 0x41, 0xBE, 0xA0] {
        let addr = cmd[9] as u16 | (cmd[10] as u16) << 8;
        let v = *mem.get(&addr).unwrap_or(&0);
        return format!("@BDC PS\r\nEE:{addr:04X}{v:02X};\x0c").into_bytes();
    }
    if cmd.len() == 20 && cmd.starts_with(b"||") {
        let addr = cmd[9] as u16 | (cmd[10] as u16) << 8;
        if write_cmd(&model, addr, cmd[11]).ok().as_deref() == Some(cmd) {
            mem.insert(addr, cmd[11]);
            // The printer keeps a mirror of the main counter (0xC0/0xC1), which
            // follows the main counter at the next start; not modelled further.
            return b"@BDC PS\r\n||:42:OK;\x0c".to_vec();
        }
        return b"@BDC PS\r\n||:42:NA;\x0c".to_vec();
    }
    b"||:41:NA;\x0c".to_vec()
}

// ---------------------------------------------------------------- link

pub enum Link {
    Practice(PracticeMemory),
    Network(Snmp),
    Usb(Box<UsbLink>),
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub state: Option<String>,
    pub error: Option<(u8, String)>,
    pub serial: Option<String>,
}

impl Status {
    pub fn pad_full(&self) -> bool {
        matches!(self.error, Some((0x10, _)))
    }
}

impl Link {
    pub fn open(dev: &Device, practice: &PracticeMemory) -> Result<Link, String> {
        Ok(match dev {
            Device::Practice => Link::Practice(practice.clone()),
            Device::Network { ip, .. } => Link::Network(Snmp::new(ip)?),
            Device::Usb { path } => Link::Usb(Box::new(UsbLink::open(path)?)),
        })
    }

    pub fn take_log(&mut self) -> Vec<String> {
        match self {
            Link::Usb(u) => std::mem::take(&mut u.log),
            _ => Vec::new(),
        }
    }

    fn command(&mut self, cmd: &[u8]) -> Result<Vec<u8>, String> {
        match self {
            Link::Practice(mem) => {
                std::thread::sleep(std::time::Duration::from_millis(15));
                Ok(practice_reply(mem, cmd))
            }
            Link::Network(s) => s.command(cmd),
            Link::Usb(u) => u.command(cmd),
        }
    }

    /// Ask the printer for its model name.
    pub fn identify(&mut self) -> Result<String, String> {
        if let Ok(reply) = self.command(b"di\x01\x00\x01") {
            let text = String::from_utf8_lossy(&reply).to_string();
            if let Some(m) = field(&text, "MDL:") {
                return Ok(m);
            }
        }
        if let Link::Network(s) = self {
            let v = s.get(&snmp::parse_oid(snmp::HR_DEVICE_DESCR))?;
            return Ok(String::from_utf8_lossy(&v).trim().to_string());
        }
        Err("The printer did not say which model it is. Pick the model yourself.".into())
    }

    pub fn status(&mut self) -> Result<Status, String> {
        let reply = self.command(b"st\x01\x00\x01")?;
        parse_status(&reply).ok_or_else(|| "The printer's status answer could not be read.".into())
    }

    pub fn read_byte(&mut self, model: &Model, addr: u16) -> Result<u8, String> {
        let reply = self.command(&read_cmd(model, addr))?;
        parse_read(&reply, addr)
    }

    /// Write one cell and read it back: a ":OK;" alone is not proof, because
    /// some firmware says OK and keeps the old value.
    pub fn write_byte(&mut self, model: &Model, addr: u16, value: u8) -> Result<(), String> {
        let reply = self.command(&write_cmd(model, addr, value)?)?;
        let text = String::from_utf8_lossy(&reply);
        if text.contains(":NA;") || text.contains("NG") {
            return Err(format!(
                "The printer refused to change cell {addr:#04X}. The write key may be wrong for this printer, \
                 or its firmware locks the memory (try \"Temporary unlock\")."
            ));
        }
        if !text.contains(":OK;") {
            return Err(format!("Unexpected answer while writing cell {addr:#04X}: {}", printable(&reply)));
        }
        let back = self.read_byte(model, addr)?;
        if back != value {
            return Err(format!(
                "The printer answered OK but cell {addr:#04X} still holds {back} (wanted {value}). \
                 Its firmware is probably locked; try \"Temporary unlock\"."
            ));
        }
        Ok(())
    }

    pub fn read_counter(&mut self, model: &Model, c: &Counter) -> Result<CounterValue, String> {
        let mut raw: u64 = 0;
        for (i, a) in c.addrs.iter().enumerate() {
            raw |= (self.read_byte(model, *a)? as u64) << (8 * i);
        }
        Ok(CounterValue { raw, percent: raw as f64 / c.divider })
    }

    pub fn read_all(&mut self, model: &Model) -> Result<Vec<CounterValue>, String> {
        model.counters().iter().map(|(_, c)| self.read_counter(model, c)).collect()
    }

    /// Temporary waste reset for firmware that locks the memory.
    pub fn temporary_reset(&mut self, serial: &str) -> Result<(), String> {
        let frame = rw_frame(serial);
        let reply = match self {
            Link::Usb(u) => u.command_tries(&frame, 20)?,
            _ => self.command(&frame)?,
        };
        let text = String::from_utf8_lossy(&reply);
        if text.contains("rw:") && text.contains(":OK;") {
            Ok(())
        } else {
            Err(format!("The printer did not accept the temporary unlock ({}).", printable(&reply)))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CounterValue {
    pub raw: u64,
    pub percent: f64,
}

pub fn read_cmd(model: &Model, addr: u16) -> Vec<u8> {
    let mut c = b"||".to_vec();
    c.extend_from_slice(&[7, 0, model.read_key[0], model.read_key[1], 0x41, 0xBE, 0xA0]);
    c.extend_from_slice(&[(addr & 0xff) as u8, (addr >> 8) as u8]);
    c
}

pub fn write_cmd(model: &Model, addr: u16, value: u8) -> Result<Vec<u8>, String> {
    if model.write_key.len() != 8 {
        return Err("This model has no write key, so it can only be read.".into());
    }
    let mut c = b"||".to_vec();
    c.extend_from_slice(&[16, 0, model.read_key[0], model.read_key[1], 0x42, 0xBD, 0x21]);
    c.extend_from_slice(&[(addr & 0xff) as u8, (addr >> 8) as u8, value]);
    c.extend(model.write_key.bytes().map(|b| if b == 0 { 0 } else { b.wrapping_add(1) }));
    Ok(c)
}

pub fn rw_frame(serial: &str) -> Vec<u8> {
    let digest = sha1_smol::Sha1::from(serial.as_bytes()).digest().bytes();
    let mut payload = vec![0x01, 0x00];
    payload.extend_from_slice(&digest);
    let mut c = b"rw".to_vec();
    c.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    c.extend(payload);
    c
}

/// Replies look like "@BDC PS\r\nEE:0030A5;" — address (4 hex) + value (2 hex).
pub fn parse_read(reply: &[u8], addr: u16) -> Result<u8, String> {
    let text = String::from_utf8_lossy(reply);
    if let Some(pos) = text.find("EE:") {
        let hex = text.get(pos + 3..pos + 9).unwrap_or("");
        if hex.len() == 6 {
            let a = u16::from_str_radix(&hex[..4], 16).ok();
            let v = u8::from_str_radix(&hex[4..], 16).ok();
            if let (Some(a), Some(v)) = (a, v) {
                if a == addr {
                    return Ok(v);
                }
                return Err(format!("Asked for cell {addr} but the printer answered for cell {a}."));
            }
        }
    }
    if text.contains("NA") {
        return Err(
            "The printer refused to share its counters: these codes are not the right ones for this printer \
             (or its firmware locks the memory). Try \"Find my codes\"."
                .into(),
        );
    }
    Err(format!("Unexpected answer: {}", printable(reply)))
}

/// Decode the parts of an "@BDC ST2" status block this app needs.
pub fn parse_status(data: &[u8]) -> Option<Status> {
    let start = data.windows(9).position(|w| w == b"BDC ST2\r\n")? + 9;
    let len = u16::from_le_bytes([*data.get(start)?, *data.get(start + 1)?]) as usize;
    let mut buf = data.get(start + 2..)?;
    if buf.len() > len {
        buf = &buf[..len];
    }
    let mut st = Status::default();
    while buf.len() >= 2 {
        let (t, l) = (buf[0], buf[1] as usize);
        let item = buf.get(2..2 + l)?;
        buf = &buf[2 + l..];
        match t {
            0x01 if l >= 1 => {
                st.state = Some(
                    match item[0] {
                        0x00 => "Error",
                        0x01 => "Self printing",
                        0x02 => "Busy",
                        0x03 => "Waiting",
                        0x04 => "Ready",
                        0x05 => "Paused",
                        0x07 => "Cleaning",
                        0x0a => "Shutting down",
                        0x0f => "Nozzle check",
                        _ => "Other",
                    }
                    .to_string(),
                )
            }
            0x02 if l >= 1 => {
                let text = match item[0] {
                    0x00 => "Fatal error",
                    0x02 => "Cover open",
                    0x04 => "Paper jam",
                    0x05 => "Ink out",
                    0x06 => "Paper out",
                    0x10 => "Waste ink pad counter full (ink overflow error)",
                    0x22 => "Maintenance box missing",
                    _ => "Other error",
                };
                st.error = Some((item[0], text.to_string()));
            }
            0x40 => st.serial = Some(String::from_utf8_lossy(item).trim().to_string()),
            _ => {}
        }
    }
    Some(st)
}

fn field(text: &str, key: &str) -> Option<String> {
    let start = text.find(key)? + key.len();
    let end = text[start..].find(';').map(|e| start + e).unwrap_or(text.len());
    let v = text[start..end].trim().to_string();
    (!v.is_empty()).then_some(v)
}

fn printable(b: &[u8]) -> String {
    b.iter()
        .map(|c| if c.is_ascii_graphic() || *c == b' ' { *c as char } else { '·' })
        .take(60)
        .collect()
}

// ---------------------------------------------------------------- storage

pub fn data_dir() -> std::path::PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(std::path::PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")))
    };
    base.unwrap_or_else(std::env::temp_dir).join("techzone-pad-resetter")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Backup {
    pub when: String,
    pub device: Device,
    pub model: String,
    pub values: Vec<(u16, u8)>,
    #[serde(skip)]
    pub file: String,
}

pub fn save_backup(b: &Backup) -> Result<String, String> {
    let dir = data_dir().join("backups");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("backup-{stamp}.json"));
    let text = serde_json::to_string_pretty(b).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

pub fn load_backups() -> Vec<Backup> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(data_dir().join("backups")) {
        for e in rd.flatten() {
            if let Ok(text) = std::fs::read_to_string(e.path()) {
                if let Ok(mut b) = serde_json::from_str::<Backup>(&text) {
                    b.file = e.path().display().to_string();
                    out.push(b);
                }
            }
        }
    }
    out.sort_by(|a, b| b.file.cmp(&a.file));
    out
}

pub fn load_custom_models() -> Vec<Model> {
    std::fs::read_to_string(data_dir().join("my-models.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_custom_models(models: &[Model]) -> Result<(), String> {
    std::fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(models).map_err(|e| e.to_string())?;
    std::fs::write(data_dir().join("my-models.json"), text).map_err(|e| e.to_string())
}

pub fn now_text() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86400;
    let (y, m, d) = civil_from_days(days as i64);
    let t = secs % 86400;
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", t / 3600, (t / 60) % 60)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn l3250() -> Model {
        crate::models::built_in().into_iter().find(|m| m.name == "L3250").unwrap()
    }
    #[test]
    fn practice_read_write() {
        let mut link = Link::Practice(new_practice_memory());
        let m = l3250();
        let before = link.read_counter(&m, &m.main_waste).unwrap();
        assert_eq!(before.raw, 6348);
        let st = link.status().unwrap();
        assert!(st.pad_full());
        assert_eq!(st.serial.as_deref(), Some(PRACTICE_SERIAL));
        for (a, v) in &m.reset {
            link.write_byte(&m, *a, *v).unwrap();
        }
        assert_eq!(link.read_counter(&m, &m.main_waste).unwrap().raw, 0);
        assert_eq!(link.identify().unwrap(), PRACTICE_MODEL);
        let wrong = crate::models::built_in().into_iter().find(|m| m.name == "L120").unwrap();
        assert!(link.read_byte(&wrong, 24).is_err());
        link.temporary_reset(PRACTICE_SERIAL).unwrap();
        assert!(link.temporary_reset("WRONG").is_err());
    }
    #[test]
    fn commands_match_published_bytes() {
        let m = l3250();
        // epson-usb docstring: snmp_oid("||", 4a 36 41 be a0 30 00) for cell 0x30.
        assert_eq!(read_cmd(&m, 0x30), vec![0x7C, 0x7C, 7, 0, 0x4A, 0x36, 0x41, 0xBE, 0xA0, 0x30, 0x00]);
        let w = write_cmd(&m, 0x36, 0x5E).unwrap();
        assert_eq!(&w[..12], &[0x7C, 0x7C, 16, 0, 0x4A, 0x36, 0x42, 0xBD, 0x21, 0x36, 0x00, 0x5E]);
        // The L3251 tool sends the write key as "Nbsjcbzb" on the wire.
        assert_eq!(&w[12..], b"Nbsjcbzb");
        assert_eq!(parse_read(b"\x00@BDC PS\r\nEE:0032AC;\x0c", 0x32).unwrap(), 0xAC);
        assert_eq!(rw_frame("X").len(), 4 + 22);
    }
}
