//! USB connection through the IEEE 1284.4 ("D4") packet protocol, which the
//! printer uses to carry maintenance commands next to print data.
//!
//! The handshake follows, step for step, the session that was verified on
//! real hardware (L3250 / L3251 over USB, published as the open-source
//! epson-usb / epson-l3251-usb-reset projects):
//!
//! 1. drain, send `@EJL 1284.4`, wait 0.2 s, read one reply;
//! 2. Init: offer revision 0x20; if the printer answers with its own (0x10 on
//!    the L3250 family), retry with that one;
//! 3. OpenChannel on socket 2 ("EPSON-CTRL");
//! 4. before every command: CreditRequest, then grant the printer 8 credits;
//! 5. send the command on socket 2, read packets until socket 2 answers.
//!
//! How the printer is reached:
//! * Linux: /dev/usb/lp* (the standard USB printer driver).
//! * Windows: the USBPRINT device interface (no driver change), trying the
//!   MI_01 interface first, which is the one that answered on the L3251.
//! * macOS: not available in this version (use Wi-Fi instead).

use std::time::Duration;

/// A two-way byte pipe to the printer.
trait Transport: Send {
    fn write_all(&mut self, data: &[u8]) -> Result<(), String>;
    /// Bytes that arrive within `ms`, or None on timeout.
    fn read_some(&mut self, ms: u64) -> Option<Vec<u8>>;
}

// ------------------------------------------------------------------ Linux

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::time::Instant;
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;

    pub fn list_devices() -> Vec<String> {
        let mut out = Vec::new();
        for dir in ["/dev/usb", "/dev"] {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    let ok = if dir == "/dev/usb" { name.starts_with("lp") } else { name.starts_with("usblp") };
                    if ok {
                        out.push(format!("{dir}/{name}"));
                    }
                }
            }
        }
        out.sort();
        out
    }

    pub struct FileTransport(pub File);

    impl Transport for FileTransport {
        fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
            let deadline = Instant::now() + Duration::from_millis(3000);
            let mut done = 0;
            while done < data.len() {
                match self.0.write(&data[done..]) {
                    Ok(0) => return Err("USB write returned nothing.".into()),
                    Ok(n) => done += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::Interrupted => {
                        if Instant::now() > deadline {
                            return Err("The printer is not accepting data (busy?).".into());
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => return Err(format!("USB write failed: {e}")),
                }
            }
            Ok(())
        }

        fn read_some(&mut self, ms: u64) -> Option<Vec<u8>> {
            let until = Instant::now() + Duration::from_millis(ms);
            let mut tmp = [0u8; 1024];
            loop {
                match self.0.read(&mut tmp) {
                    Ok(n) if n > 0 => return Some(tmp[..n].to_vec()),
                    _ => {
                        if Instant::now() >= until {
                            return None;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        }
    }

    pub fn open(path: &str) -> Result<super::UsbLink, String> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::PermissionDenied => format!(
                    "No permission to use {path}. Add your user to the \"lp\" group \
                     (then log out and in again), or run the app as administrator."
                ),
                _ if e.raw_os_error() == Some(libc::EBUSY) => {
                    format!("{path} is busy (a print job may be running). Wait and try again.")
                }
                _ => format!("Could not open {path}: {e}"),
            })?;
        super::UsbLink::connect_with(Box::new(FileTransport(f)))
    }
}

// ------------------------------------------------------------------ Windows

#[cfg(windows)]
mod win {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::core::GUID;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows_sys::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};

    /// GUID_DEVINTERFACE_USBPRINT {28d78fad-5a12-11d1-ae5b-0000f803a8c2}
    const USBPRINT: GUID = GUID {
        data1: 0x28d78fad,
        data2: 0x5a12,
        data3: 0x11d1,
        data4: [0xae, 0x5b, 0x00, 0x00, 0xf8, 0x03, 0xa8, 0xc2],
    };

    fn interface_paths() -> Vec<String> {
        let mut out = Vec::new();
        unsafe {
            let set = SetupDiGetClassDevsW(&USBPRINT, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
            if set as isize == -1 || set as isize == 0 {
                return out;
            }
            let mut index = 0u32;
            loop {
                let mut ifd: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                ifd.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
                if SetupDiEnumDeviceInterfaces(set, null(), &USBPRINT, index, &mut ifd) == 0 {
                    break;
                }
                index += 1;
                let mut need = 0u32;
                SetupDiGetDeviceInterfaceDetailW(set, &ifd, null_mut(), 0, &mut need, null_mut());
                if need < 8 {
                    continue;
                }
                let mut buf = vec![0u64; (need as usize).div_ceil(8)];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &ifd, detail, need, null_mut(), null_mut()) == 0 {
                    continue;
                }
                let start = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
                let max = (need as usize - 4) / 2;
                let mut len = 0;
                while len < max && *start.add(len) != 0 {
                    len += 1;
                }
                let path = String::from_utf16_lossy(std::slice::from_raw_parts(start, len));
                out.push(path);
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        out
    }

    /// One entry per Epson printer (VID 04B8), shown in the device list.
    pub fn list_devices() -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for p in interface_paths() {
            if !p.to_uppercase().contains("VID_04B8") {
                continue;
            }
            let key = mi_regex_free(&p, "");
            if !out.iter().any(|q| mi_regex_free(q, "") == key) {
                out.push(p);
            }
        }
        out
    }

    /// Replace an "mi_0x" part of a path (any case) with `mi`.
    fn mi_regex_free(path: &str, mi: &str) -> String {
        let lower = path.to_lowercase();
        if let Some(pos) = lower.find("mi_0") {
            if lower.len() >= pos + 5 && lower.as_bytes()[pos + 4].is_ascii_digit() {
                return format!("{}{}{}", &path[..pos], mi, &path[pos + 5..]);
            }
        }
        path.to_string()
    }

    /// The same printer can be addressed through each interface: MI_01 first.
    fn candidates(path: &str) -> Vec<String> {
        let mut out = Vec::new();
        for mi in ["mi_01", "mi_00", "mi_02"] {
            let p = mi_regex_free(path, mi);
            if !out.contains(&p) {
                out.push(p);
            }
        }
        if !out.contains(&path.to_string()) {
            out.push(path.to_string());
        }
        out
    }

    pub struct WinTransport {
        h: HANDLE,
    }

    // The handle is only used from one thread at a time (behind a Mutex).
    unsafe impl Send for WinTransport {}

    impl Drop for WinTransport {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.h);
            }
        }
    }

    impl WinTransport {
        fn open(path: &str) -> Result<Self, String> {
            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    null_mut(),
                )
            };
            if h == INVALID_HANDLE_VALUE || h.is_null() {
                return Err(format!("Could not open the USB printer (Windows error {}).", unsafe { GetLastError() }));
            }
            Ok(Self { h })
        }

        /// Run one overlapped read or write with a timeout. Returns bytes moved.
        fn io(&mut self, buf: *mut u8, len: u32, ms: u32, reading: bool) -> Option<u32> {
            unsafe {
                let ev = CreateEventW(null(), 1, 0, null());
                if ev.is_null() {
                    return None;
                }
                let mut ov: OVERLAPPED = std::mem::zeroed();
                ov.hEvent = ev;
                let mut moved = 0u32;
                let ok = if reading {
                    ReadFile(self.h, buf, len, &mut moved, &mut ov)
                } else {
                    WriteFile(self.h, buf, len, &mut moved, &mut ov)
                };
                let result = if ok != 0 {
                    Some(moved)
                } else if GetLastError() == ERROR_IO_PENDING {
                    if WaitForSingleObject(ev, ms) == WAIT_OBJECT_0 {
                        let mut got = 0u32;
                        if GetOverlappedResult(self.h, &ov, &mut got, 1) != 0 {
                            Some(got)
                        } else {
                            None
                        }
                    } else {
                        CancelIo(self.h);
                        let mut got = 0u32;
                        GetOverlappedResult(self.h, &ov, &mut got, 1);
                        None
                    }
                } else {
                    None
                };
                CloseHandle(ev);
                result
            }
        }
    }

    impl Transport for WinTransport {
        fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
            let mut done = 0usize;
            while done < data.len() {
                let mut chunk = data[done..].to_vec();
                match self.io(chunk.as_mut_ptr(), chunk.len() as u32, 3000, false) {
                    Some(n) if n > 0 => done += n as usize,
                    _ => return Err("The printer is not accepting data over USB (busy?).".into()),
                }
            }
            Ok(())
        }

        fn read_some(&mut self, ms: u64) -> Option<Vec<u8>> {
            let mut buf = vec![0u8; 1024];
            match self.io(buf.as_mut_ptr(), buf.len() as u32, ms as u32, true) {
                Some(n) if n > 0 => {
                    buf.truncate(n as usize);
                    Some(buf)
                }
                _ => None,
            }
        }
    }

    pub fn open(path: &str) -> Result<super::UsbLink, String> {
        let mut last = String::from("No USB interface answered.");
        for p in candidates(path) {
            match WinTransport::open(&p) {
                Ok(t) => match super::UsbLink::connect_with(Box::new(t)) {
                    Ok(mut link) => {
                        link.log.push(format!("Using USB interface {p}"));
                        return Ok(link);
                    }
                    Err(e) => last = e,
                },
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

// ------------------------------------------------------------------ D4 session (shared)

const ENTER_D4: &[u8] = b"\x00\x00\x00\x1b\x01@EJL 1284.4\n@EJL\n@EJL\n";
const SOCK: u8 = 0x02;
const INITIAL_REVISION: u8 = 0x20;
const REV_10: u8 = 0x10;

struct Packet {
    psid: u8,
    payload: Vec<u8>,
}

pub struct UsbLink {
    t: Box<dyn Transport>,
    buf: Vec<u8>,
    rev: u8,
    pub log: Vec<String>,
}

pub fn list_devices() -> Vec<String> {
    #[cfg(target_os = "linux")]
    return linux::list_devices();
    #[cfg(windows)]
    return win::list_devices();
    #[cfg(not(any(target_os = "linux", windows)))]
    return Vec::new();
}

/// Short name for a device path (Windows paths are long).
pub fn short_name(path: &str) -> String {
    let up = path.to_uppercase();
    if let Some(pos) = up.find("PID_") {
        return format!("Epson USB printer (PID {})", &up[pos + 4..(pos + 8).min(up.len())]);
    }
    path.to_string()
}

impl UsbLink {
    pub fn open(path: &str) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        return linux::open(path);
        #[cfg(windows)]
        return win::open(path);
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = path;
            Err("USB is not supported on this system in this version. Connect the printer by Wi-Fi instead.".into())
        }
    }

    #[allow(dead_code)]
    fn connect_with(t: Box<dyn Transport>) -> Result<Self, String> {
        let mut link = UsbLink { t, buf: Vec::new(), rev: INITIAL_REVISION, log: Vec::new() };
        link.connect()?;
        Ok(link)
    }

    fn fill(&mut self, ms: u64) -> bool {
        match self.t.read_some(ms) {
            Some(b) => {
                self.buf.extend(b);
                true
            }
            None => false,
        }
    }

    fn drain(&mut self, ms: u64) {
        while self.fill(ms) {}
        self.buf.clear();
    }

    fn recv(&mut self, ms: u64) -> Option<Packet> {
        while self.buf.len() < 6 {
            if !self.fill(ms) {
                return None;
            }
        }
        loop {
            let len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
            if len < 6 {
                let p: Vec<u8> = self.buf.drain(..6).collect();
                return Some(Packet { psid: p[0], payload: Vec::new() });
            }
            if self.buf.len() >= len {
                let p: Vec<u8> = self.buf.drain(..len).collect();
                return Some(Packet { psid: p[0], payload: p[6..].to_vec() });
            }
            if !self.fill(ms) {
                // Truncated packet: drop the header so the stream can resync.
                self.buf.drain(..6);
                return None;
            }
        }
    }

    fn send(&mut self, sock: u8, payload: &[u8], credit: u8) -> Result<(), String> {
        let len = (payload.len() + 6) as u16;
        let mut p = vec![sock, sock, (len >> 8) as u8, len as u8, credit, 0];
        p.extend_from_slice(payload);
        self.t.write_all(&p)
    }

    fn connect(&mut self) -> Result<(), String> {
        self.drain(300);
        self.t.write_all(ENTER_D4)?;
        std::thread::sleep(Duration::from_millis(200));
        let _ = self.recv(2500);

        let mut rev = INITIAL_REVISION;
        let mut ok = false;
        for _ in 0..3 {
            self.send(0, &[0x00, rev], 1)?;
            let reply = self.recv(2500).map(|p| p.payload).unwrap_or_default();
            if reply.len() >= 3 && reply[0] == 0x80 {
                if reply[1] == 0x00 {
                    ok = true;
                    break;
                }
                if reply[2] != 0 && reply[2] != rev {
                    rev = reply[2];
                    continue;
                }
            }
            break;
        }
        if !ok {
            return Err(format!(
                "The printer did not answer the USB maintenance hello (tried revision {rev:#04x}). \
                 Turn the printer off and on, unplug/replug the cable, and try again."
            ));
        }
        self.rev = rev;
        self.log.push(format!("USB maintenance link ready (protocol revision {rev:#04x})."));

        let open: Vec<u8> = if rev == REV_10 {
            vec![0x01, SOCK, SOCK, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00]
        } else {
            vec![0x01, SOCK, SOCK, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00]
        };
        self.send(0, &open, 1)?;
        let reply = self.recv(2500).map(|p| p.payload).unwrap_or_default();
        if !(reply.len() >= 2 && reply[0] == 0x81 && reply[1] == 0x00) {
            return Err(format!("The printer refused to open its maintenance channel ({}).", hex(&reply)));
        }
        Ok(())
    }

    fn credit_request(&mut self) -> Result<(), String> {
        let payload: Vec<u8> = if self.rev == REV_10 {
            vec![0x04, SOCK, SOCK, 0x00, 0x80, 0xFF, 0xFF]
        } else {
            vec![0x04, SOCK, SOCK, 0x00, 0x08]
        };
        self.send(0, &payload, 1)?;
        for _ in 0..4 {
            match self.recv(1500) {
                None => break,
                Some(p) if p.payload.first() == Some(&0x84) => break,
                Some(_) => {}
            }
        }
        Ok(())
    }

    pub fn command(&mut self, frame: &[u8]) -> Result<Vec<u8>, String> {
        self.command_tries(frame, 14)
    }

    pub fn command_tries(&mut self, frame: &[u8], tries: usize) -> Result<Vec<u8>, String> {
        self.credit_request()?;
        // Grant the printer reply credit, otherwise it stays quiet.
        self.send(0, &[0x03, SOCK, SOCK, 0x00, 0x08], 1)?;
        let _ = self.recv(1200);
        self.send(SOCK, frame, 8)?;
        for _ in 0..tries {
            if let Some(p) = self.recv(2000) {
                if p.psid == SOCK && !p.payload.is_empty() {
                    return Ok(p.payload);
                }
            }
        }
        Err("No reply from the printer over USB.".into())
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    /// A pretend printer that answers like the L3250 family: revision 0x10,
    /// socket 2, and an EEPROM read reply.
    fn fake_printer(mut s: UnixStream) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 512];
        loop {
            let n = s.read(&mut tmp).unwrap();
            buf.extend_from_slice(&tmp[..n]);
            if buf.ends_with(b"@EJL\n@EJL\n") {
                break;
            }
        }
        s.write_all(&[0, 0, 0, 8, 1, 0, 0, 0]).unwrap();
        buf.clear();
        let reply = |s: &mut UnixStream, sock: u8, p: &[u8]| {
            let len = (p.len() + 6) as u16;
            let mut v = vec![sock, sock, (len >> 8) as u8, len as u8, 1, 0];
            v.extend_from_slice(p);
            s.write_all(&v).unwrap();
        };
        loop {
            while buf.len() < 6 || buf.len() < u16::from_be_bytes([buf[2], buf[3]]) as usize {
                let n = match s.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
            }
            let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
            let pkt: Vec<u8> = buf.drain(..len).collect();
            let (sock, pl) = (pkt[0], &pkt[6..]);
            if sock == 0 {
                match pl[0] {
                    0x00 if pl[1] == 0x20 => reply(&mut s, 0, &[0x80, 0x01, 0x10]),
                    0x00 if pl[1] == 0x10 => reply(&mut s, 0, &[0x80, 0x00, 0x10]),
                    0x01 => {
                        assert_eq!(pl.len(), 11, "rev 0x10 OpenChannel has 11 bytes");
                        assert_eq!(&pl[1..3], &[2, 2]);
                        reply(&mut s, 0, &[0x81, 0x00, 2, 2, 1, 0, 1, 0, 0, 0, 0, 1]);
                    }
                    0x04 => {
                        assert_eq!(pl, &[0x04, 2, 2, 0x00, 0x80, 0xFF, 0xFF]);
                        reply(&mut s, 0, &[0x84, 0x00, 2, 2, 0, 1]);
                    }
                    0x03 => reply(&mut s, 0, &[0x83, 0x00, 2, 2]),
                    _ => {}
                }
            } else if sock == 2 {
                assert_eq!(pkt[4], 8, "data packet grants 8 credits");
                assert_eq!(&pl[..9], &[0x7C, 0x7C, 7, 0, 0x4A, 0x36, 0x41, 0xBE, 0xA0]);
                let addr = pl[9] as u16 | (pl[10] as u16) << 8;
                reply(&mut s, 2, format!("\x00@BDC PS\r\nEE:{addr:04X}CC;\x0c").as_bytes());
            }
        }
    }

    #[test]
    fn handshake_and_read_like_l3250() {
        let (a, b) = UnixStream::pair().unwrap();
        std::thread::spawn(move || fake_printer(b));
        a.set_nonblocking(true).unwrap();
        let f = File::from(std::os::fd::OwnedFd::from(a));
        let mut link = UsbLink::connect_with(Box::new(linux::FileTransport(f))).unwrap();
        assert_eq!(link.rev, REV_10);
        let r = link.command(&[0x7C, 0x7C, 7, 0, 0x4A, 0x36, 0x41, 0xBE, 0xA0, 0x30, 0x00]).unwrap();
        assert!(String::from_utf8_lossy(&r).contains("EE:0030CC;"));
        let r = link.command(&[0x7C, 0x7C, 7, 0, 0x4A, 0x36, 0x41, 0xBE, 0xA0, 0x31, 0x00]).unwrap();
        assert!(String::from_utf8_lossy(&r).contains("EE:0031CC;"));
    }
}
