//! Minimal SNMP v1 client (GET only), enough to talk to a network printer.

use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

pub const HR_DEVICE_DESCR: &str = "1.3.6.1.2.1.25.3.2.1.3.1";
/// Printer-maker "remote command" branch: the command bytes are appended to it.
pub const CTRL_BRANCH: &str = "1.3.6.1.4.1.1248.1.2.2.44.1.1.2.1";

fn push_len(out: &mut Vec<u8>, n: usize) {
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x100 {
        out.extend_from_slice(&[0x81, n as u8]);
    } else {
        out.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]);
    }
}

fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    push_len(&mut out, body.len());
    out.extend_from_slice(body);
    out
}

fn int(v: i64) -> Vec<u8> {
    let mut bytes = v.to_be_bytes().to_vec();
    while bytes.len() > 1
        && ((bytes[0] == 0 && bytes[1] & 0x80 == 0) || (bytes[0] == 0xff && bytes[1] & 0x80 != 0))
    {
        bytes.remove(0);
    }
    tlv(0x02, &bytes)
}

fn oid(arcs: &[u32]) -> Vec<u8> {
    let mut body = vec![(arcs[0] * 40 + arcs[1]) as u8];
    for &a in &arcs[2..] {
        let mut chunk = vec![(a & 0x7f) as u8];
        let mut v = a >> 7;
        while v > 0 {
            chunk.insert(0, ((v & 0x7f) as u8) | 0x80);
            v >>= 7;
        }
        body.extend(chunk);
    }
    tlv(0x06, &body)
}

pub fn parse_oid(text: &str) -> Vec<u32> {
    text.split('.').filter_map(|p| p.parse().ok()).collect()
}

pub fn get_request(community: &str, arcs: &[u32], request_id: i64) -> Vec<u8> {
    let varbind = tlv(0x30, &[oid(arcs), vec![0x05, 0x00]].concat());
    let varbinds = tlv(0x30, &varbind);
    let pdu = tlv(0xA0, &[int(request_id), int(0), int(0), varbinds].concat());
    tlv(0x30, &[int(0), tlv(0x04, community.as_bytes()), pdu].concat())
}

/// Read one TLV, returning (tag, body, rest).
fn read_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *data.first()?;
    let first = *data.get(1)? as usize;
    let (len, hdr) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7f;
        if n == 0 || n > 3 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *data.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let body = data.get(hdr..hdr + len)?;
    Some((tag, body, &data[hdr + len..]))
}

/// Pull the first value out of a GetResponse. Returns (tag, bytes).
pub fn parse_response(data: &[u8]) -> Result<(u8, Vec<u8>), String> {
    let bad = || "The printer sent a reply this app could not read.".to_string();
    let (_, msg, _) = read_tlv(data).ok_or_else(bad)?;
    let (_, _ver, rest) = read_tlv(msg).ok_or_else(bad)?;
    let (_, _community, rest) = read_tlv(rest).ok_or_else(bad)?;
    let (pdu_tag, pdu, _) = read_tlv(rest).ok_or_else(bad)?;
    if pdu_tag != 0xA2 {
        return Err(bad());
    }
    let (_, _id, rest) = read_tlv(pdu).ok_or_else(bad)?;
    let (_, err, rest) = read_tlv(rest).ok_or_else(bad)?;
    let (_, _idx, rest) = read_tlv(rest).ok_or_else(bad)?;
    if err.iter().any(|b| *b != 0) {
        return Err("The printer said it does not understand this request.".into());
    }
    let (_, vbs, _) = read_tlv(rest).ok_or_else(bad)?;
    let (_, vb, _) = read_tlv(vbs).ok_or_else(bad)?;
    let (_, _oid, rest) = read_tlv(vb).ok_or_else(bad)?;
    let (tag, value, _) = read_tlv(rest).ok_or_else(bad)?;
    if tag == 0x80 || tag == 0x81 || tag == 0x82 {
        return Err("The printer does not support this request.".into());
    }
    Ok((tag, value.to_vec()))
}

pub struct Snmp {
    sock: UdpSocket,
    target: SocketAddr,
    community: String,
    next_id: i64,
}

impl Snmp {
    pub fn new(ip: &str) -> Result<Self, String> {
        let target: SocketAddr = format!("{}:161", ip.trim())
            .parse()
            .map_err(|_| format!("\"{ip}\" is not a valid IP address (example: 192.168.1.25)."))?;
        let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
        sock.set_read_timeout(Some(Duration::from_millis(400))).ok();
        Ok(Self { sock, target, community: "public".into(), next_id: 1000 })
    }

    pub fn get(&mut self, arcs: &[u32]) -> Result<Vec<u8>, String> {
        for _attempt in 0..3 {
            self.next_id += 1;
            let id = self.next_id;
            let pkt = get_request(&self.community, arcs, id);
            self.sock.send_to(&pkt, self.target).map_err(|e| e.to_string())?;
            let deadline = Instant::now() + Duration::from_millis(1500);
            let mut buf = [0u8; 4096];
            while Instant::now() < deadline {
                match self.sock.recv_from(&mut buf) {
                    Ok((n, from)) if from.ip() == self.target.ip() => {
                        return parse_response(&buf[..n]).map(|(_, v)| v);
                    }
                    Ok(_) => continue,
                    Err(_) => continue,
                }
            }
        }
        Err(format!("No answer from {} (is the printer on, and on the same network?).", self.target.ip()))
    }

    /// Send a remote command (bytes) and return the printer's text reply.
    pub fn command(&mut self, cmd: &[u8]) -> Result<Vec<u8>, String> {
        let mut arcs = parse_oid(CTRL_BRANCH);
        arcs.extend(cmd.iter().map(|b| *b as u32));
        self.get(&arcs)
    }
}

/// Broadcast a request on the local network and list printers that answer.
pub fn discover(wait: Duration) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return found };
    sock.set_broadcast(true).ok();
    sock.set_read_timeout(Some(Duration::from_millis(200))).ok();
    let pkt = get_request("public", &parse_oid(HR_DEVICE_DESCR), 4242);
    let _ = sock.send_to(&pkt, "255.255.255.255:161");
    let deadline = Instant::now() + wait;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if let Ok((_, v)) = parse_response(&buf[..n]) {
                let name = String::from_utf8_lossy(&v).trim().to_string();
                let ip = from.ip().to_string();
                if !found.iter().any(|(i, _)| *i == ip) {
                    found.push((ip, name));
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_oid() {
        let p = get_request("public", &parse_oid("1.3.6.1.2.1.1.1.0"), 1);
        assert_eq!(p[0], 0x30);
        // Build a fake response from the request and parse it.
        let mut r = p.clone();
        let pos = r.iter().position(|b| *b == 0xA0).unwrap();
        r[pos] = 0xA2;
        let n = r.len();
        r[n - 2] = 0x04; // NULL -> empty octet string
        assert_eq!(parse_response(&r).unwrap(), (0x04, vec![]));
    }
}
