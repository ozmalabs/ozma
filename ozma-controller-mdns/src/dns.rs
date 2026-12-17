// SPDX-License-Identifier: AGPL-3.0-only
//! DNS messages as mDNS uses them (RFC 1035 wire format, RFC 6762 cache-flush
//! and unicast-response bits, RFC 6763 TXT). Decoding follows name
//! compression with a loop bound; encoding compresses names against earlier
//! ones, as zeroconf does.
//!
//! Copied from R-discovery (`ozma-discovery/src/mdns/dns.rs` at `a4f028cb7`)
//! unchanged apart from this note (C8).
//!
//! The record shapes are those of `ozma-mesh`'s browser (`discovery.rs`,
//! `parse_dns_packet`), extended with AAAA, NSEC, questions and an encoder;
//! that parser is private to ozma-mesh and fixed to `_ozma-mesh._udp`.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};

pub const TYPE_A: u16 = 1;
pub const TYPE_PTR: u16 = 12;
pub const TYPE_TXT: u16 = 16;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_SRV: u16 = 33;
pub const TYPE_NSEC: u16 = 47;
pub const TYPE_ANY: u16 = 255;
pub const CLASS_IN: u16 = 1;
/// Top bit of a record class (cache flush) or a question class (QU).
pub const CLASS_TOP: u16 = 0x8000;
pub const FLAGS_RESPONSE: u16 = 0x8400; // QR + AA, as zeroconf sends
pub const FLAGS_QUERY: u16 = 0;

/// zeroconf's TTLs: host records 120 s, others 4500 s.
pub const HOST_TTL: u32 = 120;
pub const OTHER_TTL: u32 = 4500;

const MAX_RECORDS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub name: String,
    pub qtype: u16,
    pub class: u16,
    /// QU: the asker wants a unicast answer.
    pub unicast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Ptr(String),
    Srv { priority: u16, weight: u16, port: u16, target: String },
    /// The raw character-strings.
    Txt(Vec<Vec<u8>>),
    Nsec { next: String, types: Vec<u16> },
    Other(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub rtype: u16,
    pub class: u16,
    /// Cache flush (a unique record set).
    pub unique: bool,
    pub ttl: u32,
    pub data: RData,
}

impl Record {
    pub fn new(name: &str, unique: bool, ttl: u32, data: RData) -> Self {
        let rtype = match &data {
            RData::A(_) => TYPE_A,
            RData::Aaaa(_) => TYPE_AAAA,
            RData::Ptr(_) => TYPE_PTR,
            RData::Srv { .. } => TYPE_SRV,
            RData::Txt(_) => TYPE_TXT,
            RData::Nsec { .. } => TYPE_NSEC,
            RData::Other(_) => 0,
        };
        Self { name: name.to_string(), rtype, class: CLASS_IN, unique, ttl, data }
    }

    /// TXT data as one byte string (length-prefixed character-strings).
    pub fn txt_bytes(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for e in entries {
            out.push(e.len().min(255) as u8);
            out.extend_from_slice(&e[..e.len().min(255)]);
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Message {
    pub id: u16,
    pub flags: u16,
    pub questions: Vec<Question>,
    pub answers: Vec<Record>,
    pub authorities: Vec<Record>,
    pub additionals: Vec<Record>,
}

impl Message {
    pub fn is_response(&self) -> bool {
        self.flags & 0x8000 != 0
    }

    pub fn query(questions: Vec<Question>) -> Self {
        Self { flags: FLAGS_QUERY, questions, ..Default::default() }
    }

    pub fn response(answers: Vec<Record>, additionals: Vec<Record>) -> Self {
        Self { flags: FLAGS_RESPONSE, answers, additionals, ..Default::default() }
    }

    /// Every resource record (answers, authority, additional).
    pub fn records(&self) -> impl Iterator<Item = &Record> {
        self.answers.iter().chain(&self.authorities).chain(&self.additionals)
    }

    pub fn decode(packet: &[u8]) -> Result<Self, String> {
        if packet.len() < 12 {
            return Err("DNS packet shorter than a header".into());
        }
        let u16_at = |i: usize| u16::from_be_bytes([packet[i], packet[i + 1]]);
        let id = u16_at(0);
        let flags = u16_at(2);
        let counts = [u16_at(4), u16_at(6), u16_at(8), u16_at(10)].map(usize::from);
        if counts[1] + counts[2] + counts[3] > MAX_RECORDS {
            return Err("DNS packet claims too many records".into());
        }
        let mut off = 12;
        let mut questions = Vec::new();
        for _ in 0..counts[0] {
            let (name, next) = read_name(packet, off)?;
            if next + 4 > packet.len() {
                return Err("DNS question is truncated".into());
            }
            let qtype = u16_at(next);
            let class = u16_at(next + 2);
            questions.push(Question { name, qtype, class: class & !CLASS_TOP, unicast: class & CLASS_TOP != 0 });
            off = next + 4;
        }
        let mut sections: [Vec<Record>; 3] = Default::default();
        for (s, count) in sections.iter_mut().zip(&counts[1..]) {
            for _ in 0..*count {
                let (rec, next) = read_record(packet, off)?;
                s.push(rec);
                off = next;
            }
        }
        let [answers, authorities, additionals] = sections;
        Ok(Self { id, flags, questions, answers, authorities, additionals })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.u16(self.id);
        w.u16(self.flags);
        for n in [self.questions.len(), self.answers.len(), self.authorities.len(), self.additionals.len()] {
            w.u16(n as u16);
        }
        for q in &self.questions {
            w.name(&q.name);
            w.u16(q.qtype);
            w.u16(q.class | if q.unicast { CLASS_TOP } else { 0 });
        }
        for r in self.records() {
            w.record(r);
        }
        w.buf
    }
}

fn read_record(p: &[u8], off: usize) -> Result<(Record, usize), String> {
    let (name, next) = read_name(p, off)?;
    if next + 10 > p.len() {
        return Err("DNS resource record header is truncated".into());
    }
    let rtype = u16::from_be_bytes([p[next], p[next + 1]]);
    let class = u16::from_be_bytes([p[next + 2], p[next + 3]]);
    let ttl = u32::from_be_bytes([p[next + 4], p[next + 5], p[next + 6], p[next + 7]]);
    let len = usize::from(u16::from_be_bytes([p[next + 8], p[next + 9]]));
    let start = next + 10;
    let end = start.checked_add(len).filter(|e| *e <= p.len()).ok_or("DNS record data is truncated")?;
    let rd = &p[start..end];
    let data = match rtype {
        TYPE_A if len == 4 => RData::A(Ipv4Addr::new(rd[0], rd[1], rd[2], rd[3])),
        TYPE_AAAA if len == 16 => {
            let mut o = [0u8; 16];
            o.copy_from_slice(rd);
            RData::Aaaa(Ipv6Addr::from(o))
        }
        TYPE_PTR => RData::Ptr(read_name(p, start)?.0),
        TYPE_SRV if len >= 7 => RData::Srv {
            priority: u16::from_be_bytes([rd[0], rd[1]]),
            weight: u16::from_be_bytes([rd[2], rd[3]]),
            port: u16::from_be_bytes([rd[4], rd[5]]),
            target: read_name(p, start + 6)?.0,
        },
        TYPE_TXT => {
            let mut entries = Vec::new();
            let mut c = 0;
            while c < rd.len() {
                let l = usize::from(rd[c]);
                let e = (c + 1).checked_add(l).filter(|e| *e <= rd.len()).ok_or("TXT entry is truncated")?;
                entries.push(rd[c + 1..e].to_vec());
                c = e;
            }
            RData::Txt(entries)
        }
        TYPE_NSEC => {
            let (next_name, after) = read_name(p, start)?;
            let mut types = Vec::new();
            let mut c = after;
            while c + 2 <= end {
                let window = u16::from(p[c]);
                let blen = usize::from(p[c + 1]);
                let bitmap = p.get(c + 2..c + 2 + blen).ok_or("NSEC bitmap is truncated")?;
                for (i, byte) in bitmap.iter().enumerate() {
                    for bit in 0..8 {
                        if byte & (0x80 >> bit) != 0 {
                            types.push(window * 256 + (i as u16) * 8 + bit);
                        }
                    }
                }
                c += 2 + blen;
            }
            RData::Nsec { next: next_name, types }
        }
        _ => RData::Other(rd.to_vec()),
    };
    let rec = Record { name, rtype, class: class & !CLASS_TOP, unique: class & CLASS_TOP != 0, ttl, data };
    Ok((rec, end))
}

/// A name with compression; labels are joined with `.` and end with `.`
/// (zeroconf's form, `_ozma._udp.local.`).
pub fn read_name(p: &[u8], start: usize) -> Result<(String, usize), String> {
    let mut labels: Vec<String> = Vec::new();
    let mut cursor = start;
    let mut next = None;
    let mut steps = 0;
    loop {
        steps += 1;
        if steps > 128 {
            return Err("DNS name compression loop".into());
        }
        let len = *p.get(cursor).ok_or("DNS name is truncated")?;
        if len & 0xC0 == 0xC0 {
            let low = *p.get(cursor + 1).ok_or("DNS compression pointer is truncated")?;
            let ptr = (usize::from(len & 0x3F) << 8) | usize::from(low);
            if ptr >= p.len() {
                return Err("DNS compression pointer is out of range".into());
            }
            next.get_or_insert(cursor + 2);
            cursor = ptr;
            continue;
        }
        if len & 0xC0 != 0 {
            return Err("invalid DNS label length".into());
        }
        if len == 0 {
            next.get_or_insert(cursor + 1);
            break;
        }
        let end = cursor + 1 + usize::from(len);
        let label = p.get(cursor + 1..end).ok_or("DNS label is truncated")?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        cursor = end;
    }
    let mut name = labels.join(".");
    name.push('.');
    Ok((name, next.unwrap_or(cursor)))
}

#[derive(Default)]
struct Writer {
    buf: Vec<u8>,
    names: HashMap<String, usize>,
}

impl Writer {
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn name(&mut self, name: &str) {
        let trimmed = name.trim_end_matches('.');
        let labels: Vec<&str> = if trimmed.is_empty() { Vec::new() } else { trimmed.split('.').collect() };
        for i in 0..labels.len() {
            let suffix = labels[i..].join(".").to_ascii_lowercase();
            if let Some(&at) = self.names.get(&suffix) {
                self.u16(0xC000 | at as u16);
                return;
            }
            if self.buf.len() < 0x3FFF {
                self.names.insert(suffix, self.buf.len());
            }
            let b = labels[i].as_bytes();
            let b = &b[..b.len().min(63)];
            self.buf.push(b.len() as u8);
            self.buf.extend_from_slice(b);
        }
        self.buf.push(0);
    }

    fn record(&mut self, r: &Record) {
        self.name(&r.name);
        self.u16(r.rtype);
        self.u16(r.class | if r.unique { CLASS_TOP } else { 0 });
        self.buf.extend_from_slice(&r.ttl.to_be_bytes());
        let len_at = self.buf.len();
        self.u16(0);
        let start = self.buf.len();
        match &r.data {
            RData::A(a) => self.buf.extend_from_slice(&a.octets()),
            RData::Aaaa(a) => self.buf.extend_from_slice(&a.octets()),
            RData::Ptr(n) => self.name(n),
            RData::Srv { priority, weight, port, target } => {
                self.u16(*priority);
                self.u16(*weight);
                self.u16(*port);
                self.name(target);
            }
            RData::Txt(entries) => {
                let b = Record::txt_bytes(entries);
                if b.is_empty() {
                    self.buf.push(0);
                } else {
                    self.buf.extend_from_slice(&b);
                }
            }
            RData::Nsec { next, types } => {
                self.name(next);
                let mut windows: std::collections::BTreeMap<u8, [u8; 32]> = Default::default();
                for t in types {
                    let w = windows.entry((t >> 8) as u8).or_insert([0; 32]);
                    let low = (t & 0xFF) as usize;
                    w[low / 8] |= 0x80 >> (low % 8);
                }
                for (win, bits) in windows {
                    let len = bits.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
                    self.buf.push(win);
                    self.buf.push(len as u8);
                    self.buf.extend_from_slice(&bits[..len]);
                }
            }
            RData::Other(b) => self.buf.extend_from_slice(b),
        }
        let len = (self.buf.len() - start) as u16;
        self.buf[len_at..len_at + 2].copy_from_slice(&len.to_be_bytes());
    }
}

/// TXT entries as zeroconf's `ServiceInfo.properties`: split at the first
/// `=`, a key without `=` has no value, the first occurrence of a key wins.
pub fn txt_properties(entries: &[Vec<u8>]) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    let mut out: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    for e in entries {
        let (k, v) = match e.iter().position(|b| *b == b'=') {
            Some(i) => (e[..i].to_vec(), Some(e[i + 1..].to_vec())),
            None => (e.clone(), None),
        };
        if out.iter().any(|(x, _)| *x == k) {
            continue;
        }
        out.push((k, v));
    }
    out
}

/// Lowercase a DNS name for comparison (names are case-insensitive).
pub fn key(name: &str) -> String {
    name.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_with_compression() {
        let m = Message::response(
            vec![
                Record::new("_x._tcp.local.", false, OTHER_TTL, RData::Ptr("a._x._tcp.local.".into())),
                Record::new("a._x._tcp.local.", true, HOST_TTL, RData::Srv { priority: 0, weight: 0, port: 7380, target: "a.local.".into() }),
                Record::new("a._x._tcp.local.", true, OTHER_TTL, RData::Txt(vec![b"k=v".to_vec(), b"flag".to_vec()])),
            ],
            vec![
                Record::new("a.local.", true, HOST_TTL, RData::A(Ipv4Addr::new(127, 0, 0, 1))),
                Record::new("a.local.", true, HOST_TTL, RData::Nsec { next: "a.local.".into(), types: vec![TYPE_A] }),
            ],
        );
        let bytes = m.encode();
        assert_eq!(Message::decode(&bytes).unwrap(), m);
        assert_eq!(txt_properties(&[b"k=v".to_vec(), b"k=w".to_vec(), b"f".to_vec()]), vec![(b"k".to_vec(), Some(b"v".to_vec())), (b"f".to_vec(), None)]);
    }

    #[test]
    fn rejects_loops_and_truncation() {
        let mut p = vec![0u8; 12];
        p[5] = 1;
        p.extend_from_slice(&[0xC0, 12]);
        assert!(Message::decode(&p).is_err());
        assert!(Message::decode(&[0; 5]).is_err());
    }
}
