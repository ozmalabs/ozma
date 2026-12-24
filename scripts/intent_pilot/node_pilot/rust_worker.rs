// Standalone rustc-compiled resident worker for the intent-pilot protocol.
// Standard library only; no crates, no network, no service.
//
// Build: rustc -O --edition=2021 rust_worker.rs -o build/node_pilot_rust_worker

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

const SAFE_MIN: i64 = -9007199254740991;
const SAFE_MAX: i64 = 9007199254740991;

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool,
    Int(i64),
    Float(f64),
    Str(String),
    Arr,
    Obj(Vec<(String, Json)>),
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Parser { bytes: text.as_bytes(), pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<Json, ()> {
        self.skip_ws();
        match self.peek().ok_or(())? {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => Ok(Json::Str(self.parse_string()?)),
            b't' => self.parse_literal(b"true", Json::Bool),
            b'f' => self.parse_literal(b"false", Json::Bool),
            b'n' => self.parse_literal(b"null", Json::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(()),
        }
    }

    fn parse_literal(&mut self, literal: &[u8], value: Json) -> Result<Json, ()> {
        if self.bytes.len() - self.pos < literal.len() {
            return Err(());
        }
        if &self.bytes[self.pos..self.pos + literal.len()] != literal {
            return Err(());
        }
        self.pos += literal.len();
        Ok(value)
    }

    fn parse_object(&mut self) -> Result<Json, ()> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(());
            }
            self.pos += 1;
            let value = self.parse_value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(entries));
                }
                _ => return Err(()),
            }
        }
    }

    fn parse_array(&mut self) -> Result<Json, ()> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr);
        }
        loop {
            self.parse_value()?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr);
                }
                _ => return Err(()),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, ()> {
        if self.bytes.len() - self.pos < 4 {
            return Err(());
        }
        let mut value: u16 = 0;
        for i in 0..4 {
            let digit = match self.bytes[self.pos + i] {
                b'0'..=b'9' => (self.bytes[self.pos + i] - b'0') as u16,
                b'a'..=b'f' => (self.bytes[self.pos + i] - b'a' + 10) as u16,
                b'A'..=b'F' => (self.bytes[self.pos + i] - b'A' + 10) as u16,
                _ => return Err(()),
            };
            value = (value << 4) | digit;
        }
        self.pos += 4;
        Ok(value)
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        self.pos += 1; // opening quote
        let mut out: Vec<u16> = Vec::new();
        loop {
            let byte = *self.bytes.get(self.pos).ok_or(())?;
            self.pos += 1;
            match byte {
                b'"' => break,
                b'\\' => {
                    let escape = *self.bytes.get(self.pos).ok_or(())?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push(b'"' as u16),
                        b'\\' => out.push(b'\\' as u16),
                        b'/' => out.push(b'/' as u16),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n' as u16),
                        b'r' => out.push(b'\r' as u16),
                        b't' => out.push(b'\t' as u16),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code)
                                && self.bytes.get(self.pos) == Some(&b'\\')
                                && self.bytes.get(self.pos + 1) == Some(&b'u')
                            {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    // Keep the UTF-16 surrogate pair; from_utf16 decodes it.
                                    out.push(code);
                                    out.push(low);
                                } else {
                                    out.push(code);
                                    out.push(low);
                                }
                            } else {
                                out.push(code);
                            }
                        }
                        _ => return Err(()),
                    }
                }
                0x00..=0x1F => return Err(()),
                other => out.push(other as u16),
            }
        }
        String::from_utf16(&out).map_err(|_| ())
    }

    fn parse_number(&mut self) -> Result<Json, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digit_start {
            return Err(());
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let fraction_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == fraction_start {
                return Err(());
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            let exponent_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exponent_start {
                return Err(());
            }
        }
        let token = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        if is_float {
            let value: f64 = token.parse().map_err(|_| ())?;
            Ok(Json::Float(value))
        } else {
            match token.parse::<i64>() {
                Ok(value) => Ok(Json::Int(value)),
                Err(_) => Ok(Json::Float(token.parse::<f64>().map_err(|_| ())?)),
            }
        }
    }
}

fn parse_json(text: &str) -> Result<Json, ()> {
    let mut parser = Parser::new(text);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(());
    }
    Ok(value)
}

fn integer_value(value: &Json) -> Option<i64> {
    match value {
        Json::Int(n) => {
            if *n >= SAFE_MIN && *n <= SAFE_MAX {
                Some(*n)
            } else {
                None
            }
        }
        Json::Float(f) => {
            if f.is_finite()
                && f.fract() == 0.0
                && *f >= SAFE_MIN as f64
                && *f <= SAFE_MAX as f64
            {
                Some(*f as i64)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn lookup<'a>(entries: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    entries.iter().rev().find(|(name, _)| name == key).map(|(_, value)| value)
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 32
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
}

#[derive(Clone)]
struct Row {
    value: i64,
    version: i64,
}

struct State {
    seq: i64,
    rows: BTreeMap<String, Row>,
}

impl State {
    fn new() -> Self {
        State { seq: 0, rows: BTreeMap::new() }
    }

    fn checksum(&self) -> String {
        let mut hash: u64 = 0xcbf29ce484222325;
        for (key, row) in &self.rows {
            let text = format!("{}:{}:{};", key, row.value, row.version);
            for byte in text.bytes() {
                hash ^= byte as u64;
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
        format!("{:016x}", hash)
    }
}

fn error_line(code: &str) -> String {
    format!("{{\"ok\":false,\"type\":\"error\",\"code\":\"{}\"}}", code)
}

fn ready_line() -> String {
    "{\"ok\":true,\"type\":\"ready\",\"protocol\":1}".to_string()
}

fn snapshot_line(state: &State) -> String {
    let mut items = String::new();
    for (index, (key, row)) in state.rows.iter().enumerate() {
        if index > 0 {
            items.push(',');
        }
        items.push_str(&format!(
            "{{\"key\":\"{}\",\"value\":{},\"version\":{}}}",
            key, row.value, row.version
        ));
    }
    format!(
        "{{\"ok\":true,\"type\":\"result\",\"op\":\"snapshot\",\"seq\":{},\"count\":{},\"items\":[{}],\"checksum\":\"{}\"}}",
        state.seq,
        state.rows.len(),
        items,
        state.checksum()
    )
}

fn shutdown_line(state: &State) -> String {
    format!(
        "{{\"ok\":true,\"type\":\"shutdown\",\"seq\":{},\"count\":{},\"checksum\":\"{}\"}}",
        state.seq,
        state.rows.len(),
        state.checksum()
    )
}

// Returns (reply line, should_stop).
fn handle_line(state: &mut State, raw_line: &str) -> (String, bool) {
    let line = raw_line.trim();
    if line.is_empty() {
        return (error_line("empty_line"), false);
    }
    let parsed = match parse_json(line) {
        Ok(value) => value,
        Err(()) => return (error_line("bad_json"), false),
    };
    let entries = match parsed {
        Json::Obj(entries) => entries,
        _ => return (error_line("bad_request"), false),
    };
    let op = match lookup(&entries, "op") {
        Some(Json::Str(op)) => op.as_str(),
        _ => return (error_line("bad_request"), false),
    };

    match op {
        "ready" => return (ready_line(), false),
        "snapshot" => return (snapshot_line(state), false),
        "shutdown" => return (shutdown_line(state), true),
        "add" | "set" | "del" | "get" => {}
        _ => return (error_line("unknown_op"), false),
    }

    let key = match lookup(&entries, "key") {
        Some(Json::Str(key)) if valid_key(key) => key.clone(),
        _ => return (error_line("bad_key"), false),
    };

    if op == "get" {
        if let Some(row) = state.rows.get(&key) {
            return (
                format!(
                    "{{\"ok\":true,\"type\":\"result\",\"op\":\"get\",\"key\":\"{}\",\"exists\":true,\"value\":{},\"version\":{}}}",
                    key, row.value, row.version
                ),
                false,
            );
        }
        return (
            format!(
                "{{\"ok\":true,\"type\":\"result\",\"op\":\"get\",\"key\":\"{}\",\"exists\":false}}",
                key
            ),
            false,
        );
    }

    let seq = match lookup(&entries, "seq").and_then(integer_value) {
        Some(seq) => seq,
        None => return (error_line("bad_seq"), false),
    };

    let mut new_value: i64 = 0;
    if op == "add" || op == "set" {
        match lookup(&entries, "value").and_then(integer_value) {
            Some(value) => new_value = value,
            None => return (error_line("bad_value"), false),
        }
    }

    if seq != state.seq + 1 {
        return (error_line("seq_mismatch"), false);
    }

    match op {
        "add" => {
            if state.rows.contains_key(&key) {
                return (error_line("key_exists"), false);
            }
            state.rows.insert(key.clone(), Row { value: new_value, version: 1 });
            state.seq = seq;
            (
                format!(
                    "{{\"ok\":true,\"type\":\"result\",\"op\":\"add\",\"key\":\"{}\",\"seq\":{},\"value\":{},\"version\":1,\"count\":{}}}",
                    key,
                    seq,
                    new_value,
                    state.rows.len()
                ),
                false,
            )
        }
        "set" => {
            let next_version = match state.rows.get(&key) {
                Some(row) => row.version + 1,
                None => return (error_line("key_missing"), false),
            };
            state.rows.insert(key.clone(), Row { value: new_value, version: next_version });
            state.seq = seq;
            (
                format!(
                    "{{\"ok\":true,\"type\":\"result\",\"op\":\"set\",\"key\":\"{}\",\"seq\":{},\"value\":{},\"version\":{},\"count\":{}}}",
                    key,
                    seq,
                    new_value,
                    next_version,
                    state.rows.len()
                ),
                false,
            )
        }
        "del" => {
            let deleted_version = match state.rows.remove(&key) {
                Some(row) => row.version,
                None => return (error_line("key_missing"), false),
            };
            state.seq = seq;
            (
                format!(
                    "{{\"ok\":true,\"type\":\"result\",\"op\":\"del\",\"key\":\"{}\",\"seq\":{},\"deleted_version\":{},\"count\":{}}}",
                    key,
                    seq,
                    deleted_version,
                    state.rows.len()
                ),
                false,
            )
        }
        _ => unreachable!(),
    }
}

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    let mut state = State::new();

    let _ = writeln!(writer, "{}", ready_line());
    let _ = writer.flush();

    let mut buffer: Vec<u8> = Vec::with_capacity(16384);
    loop {
        buffer.clear();
        let read = match reader.read_until(b'\n', &mut buffer) {
            Ok(read) => read,
            Err(_) => break,
        };
        if read == 0 {
            break;
        }
        if buffer.last() == Some(&b'\n') {
            buffer.pop();
        }
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
        let line = match std::str::from_utf8(&buffer) {
            Ok(line) => line.to_string(),
            Err(_) => {
                let _ = writeln!(writer, "{}", error_line("bad_json"));
                let _ = writer.flush();
                continue;
            }
        };
        let (reply, stop) = handle_line(&mut state, &line);
        if writeln!(writer, "{}", reply).is_err() {
            break;
        }
        if writer.flush().is_err() {
            break;
        }
        if stop {
            break;
        }
    }
}
