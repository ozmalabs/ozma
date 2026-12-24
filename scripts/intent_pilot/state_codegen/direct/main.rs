const FIELD_OP:&str="op";
const FIELD_KEY:&str="key";
const FIELD_SEQ:&str="seq";
const FIELD_VALUE:&str="value";
// L2 direct command decoding for generated workers.
//
// This file is included into a scope that supplies the graph-derived field
// names FIELD_OP, FIELD_KEY, FIELD_SEQ and FIELD_VALUE as `&str`.
// Dependencies:
//   serde = "1"
//   serde_json = { version = "1", features = ["raw_value"] }

const DIRECT_COMMAND_SAFE_MAX: i64 = 9_007_199_254_740_991;
const DIRECT_COMMAND_EXP_LIMIT: i64 = 1_000_000_000_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command<'a> {
    Invalid,
    Op {
        op: std::borrow::Cow<'a, str>,
        key: Option<std::borrow::Cow<'a, str>>,
        seq: Option<i64>,
        value: Option<i64>,
    },
}

pub fn decode(line: &str) -> Result<Command<'_>, &'static str> {
    let line = line.trim();
    if line.is_empty() {
        return Err("empty_line");
    }
    if !line.starts_with('{') {
        let _: &serde_json::value::RawValue = serde_json::from_str(line).map_err(|_| "bad_json")?;
        return Ok(Command::Invalid);
    }
    serde_json::from_str::<Command<'_>>(line).map_err(|_| "bad_json")
}

impl<'de> serde::Deserialize<'de> for Command<'de> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(DirectCommandVisitor)
    }
}

// Parse a validated JSON number token exactly, accepting integral decimal and
// exponent forms. This avoids losing boundary values through intermediate f64
// rounding and treats out-of-range exponents as unusable rather than syntax
// errors.
fn direct_command_parse_safe_int(token: &str) -> Option<i64> {
    let bytes = token.as_bytes();
    let mut index = 0;
    let mut negative = false;
    if bytes.get(index) == Some(&b'-') {
        negative = true;
        index += 1;
    }

    let int_start = index;
    while matches!(bytes.get(index), Some(b'0'..=b'9')) {
        index += 1;
    }
    let int_digits = &token[int_start..index];

    let mut frac_digits = "";
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let frac_start = index;
        while matches!(bytes.get(index), Some(b'0'..=b'9')) {
            index += 1;
        }
        frac_digits = &token[frac_start..index];
    }

    let mut exponent = 0i64;
    if matches!(bytes.get(index), Some(b'e') | Some(b'E')) {
        index += 1;
        let mut exp_negative = false;
        if bytes.get(index) == Some(&b'-') {
            exp_negative = true;
            index += 1;
        } else if bytes.get(index) == Some(&b'+') {
            index += 1;
        }
        let mut magnitude = 0i64;
        while let Some(&byte @ b'0'..=b'9') = bytes.get(index) {
            magnitude = magnitude
                .saturating_mul(10)
                .saturating_add(i64::from(byte - b'0'))
                .min(DIRECT_COMMAND_EXP_LIMIT);
            index += 1;
        }
        exponent = if exp_negative { -magnitude } else { magnitude };
    }

    let total_len = int_digits.len() + frac_digits.len();
    let mut leading_zeros = 0usize;
    for &byte in int_digits.as_bytes() {
        if byte == b'0' {
            leading_zeros += 1;
        } else {
            break;
        }
    }
    if leading_zeros == int_digits.len() {
        for &byte in frac_digits.as_bytes() {
            if byte == b'0' {
                leading_zeros += 1;
            } else {
                break;
            }
        }
    }
    if leading_zeros == total_len {
        return Some(0);
    }

    let mut trailing_zeros = 0i64;
    for &byte in frac_digits.as_bytes().iter().rev() {
        if byte == b'0' {
            trailing_zeros += 1;
        } else {
            break;
        }
    }
    if trailing_zeros as usize == frac_digits.len() {
        for &byte in int_digits.as_bytes().iter().rev() {
            if byte == b'0' {
                trailing_zeros += 1;
            } else {
                break;
            }
        }
    }

    let exp = exponent
        .saturating_sub(frac_digits.len() as i64)
        .saturating_add(trailing_zeros);
    if exp < 0 {
        return None;
    }
    let exp = exp as usize;
    let significant_len = total_len - leading_zeros - trailing_zeros as usize;
    if exp > 16 || significant_len + exp > 16 {
        return None;
    }

    let mut magnitude = 0u64;
    let digits = int_digits
        .bytes()
        .chain(frac_digits.bytes())
        .skip(leading_zeros)
        .take(significant_len);
    for byte in digits {
        magnitude = magnitude
            .checked_mul(10)?
            .checked_add(u64::from(byte - b'0'))?;
    }
    for _ in 0..exp {
        magnitude = magnitude.checked_mul(10)?;
    }
    if magnitude > DIRECT_COMMAND_SAFE_MAX as u64 {
        return None;
    }

    let magnitude = magnitude as i64;
    Some(if negative { -magnitude } else { magnitude })
}

fn direct_command_parse_maybe_int(text: &str) -> Option<i64> {
    let text = text.trim();
    match text.as_bytes().first() {
        Some(b'-') | Some(b'0'..=b'9') => direct_command_parse_safe_int(text),
        _ => None,
    }
}

fn direct_command_parse_maybe_string<'de>(
    text: &'de str,
) -> Result<Option<std::borrow::Cow<'de, str>>, serde_json::Error> {
    let text = text.trim_start();
    if !text.starts_with('"') {
        return Ok(None);
    }
    serde_json::from_str::<DirectCommandString<'de>>(text).map(|value| Some(value.0))
}

struct DirectCommandVisitor;

impl<'de> serde::de::Visitor<'de> for DirectCommandVisitor {
    type Value = Command<'de>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut op = None;
        let mut key = None;
        let mut seq = None;
        let mut value = None;
        while let Some(field) = map.next_key::<DirectCommandString>()? {
            let field = field.0;
            if field.as_ref() == FIELD_OP {
                let raw: &'de serde_json::value::RawValue = map.next_value::<DirectCommandRaw>()?.0;
                op = direct_command_parse_maybe_string(raw.get())
                    .map_err(serde::de::Error::custom)?;
            } else if field.as_ref() == FIELD_KEY {
                let raw: &'de serde_json::value::RawValue = map.next_value::<DirectCommandRaw>()?.0;
                key = direct_command_parse_maybe_string(raw.get())
                    .map_err(serde::de::Error::custom)?;
            } else if field.as_ref() == FIELD_SEQ {
                let raw: &'de serde_json::value::RawValue = map.next_value::<DirectCommandRaw>()?.0;
                seq = direct_command_parse_maybe_int(raw.get());
            } else if field.as_ref() == FIELD_VALUE {
                let raw: &'de serde_json::value::RawValue = map.next_value::<DirectCommandRaw>()?.0;
                value = direct_command_parse_maybe_int(raw.get());
            } else {
                let _: DirectCommandRaw = map.next_value()?;
            }
        }
        Ok(match op {
            Some(op) => Command::Op {
                op,
                key,
                seq,
                value,
            },
            None => Command::Invalid,
        })
    }
}

struct DirectCommandRaw<'de>(&'de serde_json::value::RawValue);

impl<'de> serde::Deserialize<'de> for DirectCommandRaw<'de> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        <&'de serde_json::value::RawValue as serde::Deserialize<'de>>::deserialize(deserializer)
            .map(DirectCommandRaw)
    }
}

struct DirectCommandString<'de>(std::borrow::Cow<'de, str>);

impl<'de> serde::Deserialize<'de> for DirectCommandString<'de> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer
            .deserialize_str(DirectCommandStringVisitor)
            .map(DirectCommandString)
    }
}

struct DirectCommandStringVisitor;

impl<'de> serde::de::Visitor<'de> for DirectCommandStringVisitor {
    type Value = std::borrow::Cow<'de, str>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a string")
    }

    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Ok(std::borrow::Cow::Borrowed(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Ok(std::borrow::Cow::Owned(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Ok(std::borrow::Cow::Owned(value))
    }
}

#[cfg(test)]
mod direct_command_tests {
    use super::*;
    use std::borrow::Cow;

    fn assert_borrowed_from(line: &str, text: &str) {
        let base = line.as_ptr() as usize;
        let address = text.as_ptr() as usize;
        assert!(
            address >= base && address < base + line.len(),
            "string was not borrowed from the input"
        );
    }

    #[test]
    fn empty_and_syntax_errors() {
        assert_eq!(decode(""), Err("empty_line"));
        assert_eq!(decode(" \t\r\n"), Err("empty_line"));

        for line in [
            "{",
            "{\"op\":}",
            "{\"op\":\"ready\"",
            "{\"op\":\"ready\",}",
            "{\"op\":\"ready\"} trailing",
            "{\"op\":\"ready\"}{\"op\":\"ready\"}",
            "[1,]",
            "{\"unknown\":[1,]}",
            "{\"unknown\":{\"a\":1,}}",
            "{\"op\":\"\\q\"}",
            "{\"op\":\"ready\",\"unknown\":\"\\q\"}",
            "\"unterminated",
        ] {
            assert_eq!(decode(line), Err("bad_json"), "{line}");
        }
    }

    #[test]
    fn non_objects_are_invalid() {
        for line in [
            "null",
            "true",
            "false",
            "0",
            "-1",
            "1.5",
            "1e400",
            "\"text\"",
            "[]",
            "[1, 2, {\"op\":\"add\"}]",
            "[1e400]",
        ] {
            assert_eq!(decode(line), Ok(Command::Invalid), "{line}");
        }
        assert_eq!(decode("[1,]"), Err("bad_json"));
    }

    #[test]
    fn absent_or_non_string_op_is_invalid() {
        for line in [
            "{}",
            "{\"key\":\"a\",\"seq\":1,\"value\":2}",
            "{\"op\":null}",
            "{\"op\":1}",
            "{\"op\":1.0}",
            "{\"op\":true}",
            "{\"op\":[]}",
            "{\"op\":[1,2]}",
            "{\"op\":{}}",
            "{\"op\":{\"nested\":\"add\"}}",
        ] {
            assert_eq!(decode(line), Ok(Command::Invalid), "{line}");
        }
    }

    #[test]
    fn decodes_and_borrows_canonical_strings() {
        let line = concat!(
            "{\"op\":\"add\",\"key\":\"alpha\",\"seq\":1,\"value\":-2,",
            "\"ignored\":{\"nested\":[true,null,\"text\"]}}"
        );
        let command = decode(line).unwrap();
        match &command {
            Command::Op {
                op,
                key,
                seq,
                value,
            } => {
                assert_eq!(op.as_ref(), "add");
                assert_eq!(key.as_deref(), Some("alpha"));
                assert_eq!(*seq, Some(1));
                assert_eq!(*value, Some(-2));
                assert!(matches!(op, Cow::Borrowed(_)));
                assert!(matches!(key, Some(Cow::Borrowed(_))));
                assert_borrowed_from(line, op.as_ref());
                assert_borrowed_from(line, key.as_deref().unwrap());
            }
            Command::Invalid => panic!("expected op"),
        }
    }

    #[test]
    fn decodes_escaped_strings_as_cow_owned() {
        let line = r#"{"op":"a\u0064d","key":"line\n\"quote\"\\\u263a","seq":1e3,"value":-2.5e1}"#;
        match decode(line).unwrap() {
            Command::Op {
                op,
                key,
                seq,
                value,
            } => {
                assert_eq!(op.as_ref(), "add");
                assert!(matches!(op, Cow::Owned(_)));
                let key = key.expect("key");
                assert_eq!(key.as_ref(), "line\n\"quote\"\\\u{263a}");
                assert!(matches!(key, Cow::Owned(_)));
                assert_eq!(seq, Some(1000));
                assert_eq!(value, Some(-25));
            }
            Command::Invalid => panic!("expected op"),
        }
    }

    #[test]
    fn recognizes_escaped_field_names_and_ignores_unknown_fields() {
        let line = r#"{"\u006fp":"a\u0064d","k\u0065y":"k","unknown":[1,2]}"#;
        match decode(line).unwrap() {
            Command::Op {
                op,
                key,
                seq,
                value,
            } => {
                assert_eq!(op.as_ref(), "add");
                assert_eq!(key.as_deref(), Some("k"));
                assert_eq!(seq, None);
                assert_eq!(value, None);
            }
            Command::Invalid => panic!("expected op"),
        }
    }

    #[test]
    fn wrong_types_and_missing_fields_map_to_none() {
        match decode(r#"{"op":"set","key":7,"seq":"12","value":false,"other":{"seq":1,"value":2}}"#)
            .unwrap()
        {
            Command::Op {
                op,
                key,
                seq,
                value,
            } => {
                assert_eq!(op.as_ref(), "set");
                assert_eq!(key, None);
                assert_eq!(seq, None);
                assert_eq!(value, None);
            }
            Command::Invalid => panic!("expected op"),
        }

        match decode(r#"{"op":"get","key":null,"seq":[1],"value":{"a":1}}"#).unwrap() {
            Command::Op {
                op,
                key,
                seq,
                value,
            } => {
                assert_eq!(op.as_ref(), "get");
                assert_eq!(key, None);
                assert_eq!(seq, None);
                assert_eq!(value, None);
            }
            Command::Invalid => panic!("expected op"),
        }

        match decode(r#"{"op":"ready"}"#).unwrap() {
            Command::Op {
                key, seq, value, ..
            } => {
                assert_eq!(key, None);
                assert_eq!(seq, None);
                assert_eq!(value, None);
            }
            Command::Invalid => panic!("expected op"),
        }
    }

    #[test]
    fn safe_integer_boundaries_and_float_forms() {
        let cases: &[(&str, Option<i64>)] = &[
            ("0", Some(0)),
            ("-0", Some(0)),
            ("0.0", Some(0)),
            ("-0.0", Some(0)),
            ("1", Some(1)),
            ("1.0", Some(1)),
            ("1.00", Some(1)),
            ("1e0", Some(1)),
            ("1e-0", Some(1)),
            ("1e3", Some(1000)),
            ("100e-2", Some(1)),
            ("-2.5e1", Some(-25)),
            ("1.50e1", Some(15)),
            ("9007199254740991", Some(9_007_199_254_740_991)),
            ("9007199254740991.0", Some(9_007_199_254_740_991)),
            ("9007199254740991.00", Some(9_007_199_254_740_991)),
            ("-9007199254740991", Some(-9_007_199_254_740_991)),
            ("-9007199254740991.0", Some(-9_007_199_254_740_991)),
            ("9.007199254740991e15", Some(9_007_199_254_740_991)),
            ("9007199254740992", None),
            ("-9007199254740992", None),
            ("9007199254740992.0", None),
            ("9007199254740990.5", None),
            ("9007199254740991.5", None),
            ("9.007199254740992e15", None),
            ("1e16", None),
            ("1e20", None),
            ("1e400", None),
            ("1e-400", None),
            ("999999999999999999999999999999999999", None),
            ("1.5", None),
            ("-2.25", None),
            ("1e-1", None),
            ("\"1\"", None),
            ("null", None),
            ("true", None),
        ];

        for &(token, expected) in cases {
            let line = format!(r#"{{"op":"add","key":"k","seq":{token},"value":{token}}}"#);
            match decode(&line).unwrap() {
                Command::Op { seq, value, .. } => {
                    assert_eq!(seq, expected, "seq for {token}");
                    assert_eq!(value, expected, "value for {token}");
                }
                Command::Invalid => panic!("expected op for {token}"),
            }
        }
    }

    #[test]
    fn zero_with_large_exponent_is_a_safe_zero() {
        match decode(r#"{"op":"add","seq":0e999999999999999999999}"#).unwrap() {
            Command::Op { seq, .. } => assert_eq!(seq, Some(0)),
            Command::Invalid => panic!("expected op"),
        }
    }

    #[test]
    fn extreme_unknown_and_ignored_values_do_not_break_syntax() {
        let line = r#"{"op":"ready","unknown":1e400,"other":[1e400,{"x":-1e400}]}"#;
        match decode(line).unwrap() {
            Command::Op { op, .. } => assert_eq!(op.as_ref(), "ready"),
            Command::Invalid => panic!("expected op"),
        }
    }

    #[test]
    fn duplicate_fields_use_the_last_value() {
        match decode(r#"{"op":"add","op":"set","seq":1,"seq":2}"#).unwrap() {
            Command::Op { op, seq, .. } => {
                assert_eq!(op.as_ref(), "set");
                assert_eq!(seq, Some(2));
            }
            Command::Invalid => panic!("expected op"),
        }

        assert_eq!(decode(r#"{"op":"add","op":9}"#), Ok(Command::Invalid));
        match decode(r#"{"op":9,"op":"ready","seq":1,"seq":"bad"}"#).unwrap() {
            Command::Op { op, seq, .. } => {
                assert_eq!(op.as_ref(), "ready");
                assert_eq!(seq, None);
            }
            Command::Invalid => panic!("expected op"),
        }
    }

    #[test]
    fn surrounding_json_whitespace_is_accepted() {
        match decode(" \t{\"op\":\"ready\"}\r\n").unwrap() {
            Command::Op { op, .. } => assert_eq!(op.as_ref(), "ready"),
            Command::Invalid => panic!("expected op"),
        }
        match decode(" { \"op\" : \"add\" , \"key\" : \"k\" , \"seq\" : 1 } ").unwrap() {
            Command::Op {
                op,
                key,
                seq,
                value,
                ..
            } => {
                assert_eq!(op.as_ref(), "add");
                assert_eq!(key.as_deref(), Some("k"));
                assert_eq!(seq, Some(1));
                assert_eq!(value, None);
            }
            Command::Invalid => panic!("expected op"),
        }
    }
}
use std::fmt::Write as _;
use std::io::{BufRead, Write};

#[derive(Default)]
struct State {
    seq: i64,
    rows: std::collections::BTreeMap<String, Row>,
}
#[derive(Clone, Copy)]
struct Row {
    value: i64,
    version: i64,
}

fn main() {
    let persistent = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--persistent" => true,
        _ => panic!("unexpected arguments"),
    };
    let mut output = std::io::BufWriter::new(std::io::stdout().lock());
    let mut input = std::io::stdin().lock();
    let mut bytes = Vec::with_capacity(256);
    let mut reply = String::with_capacity(256);
    for _ in 0..64 {
        let mut state = State::default();
        reply.clear();
        step(&mut state, decode(r#"{"op":"ready"}"#), &mut reply);
        writeln!(output, "{reply}").unwrap();
        output.flush().unwrap();
        let mut budget = 0;
        for line in 1..=4096 {
            use std::io::Read;
            bytes.clear();
            if input
                .by_ref()
                .take(4098)
                .read_until(b'\n', &mut bytes)
                .unwrap()
                == 0
            {
                return;
            }
            budget += bytes.len();
            assert!(budget <= 131072, "stream budget");
            if bytes.last() == Some(&b'\n') {
                bytes.pop();
                if bytes.last() == Some(&b'\r') {
                    bytes.pop();
                }
            }
            assert!(bytes.len() <= 4096, "line budget");
            reply.clear();
            let stop = step(
                &mut state,
                decode(std::str::from_utf8(&bytes).unwrap()),
                &mut reply,
            );
            writeln!(output, "{reply}").unwrap();
            output.flush().unwrap();
            if stop {
                if persistent {
                    break;
                }
                return;
            }
            assert!(line < 4096, "missing shutdown");
        }
    }
}

fn quoted(out:&mut String,key:&str){out.push('"');out.push_str(key);out.push('"');}
fn error(out:&mut String,code:&str){ out.push('{');
out.push_str("\"ok\":false");
out.push_str(",\"type\":\"error\"");
out.push_str(",\"code\":");out.push_str(code);
out.push('}');
 }
fn step(state:&mut State,input:Result<Command<'_>,&'static str>,out:&mut String)->bool {
    let cmd=match input {Ok(c)=>c,Err(e)=>{ error(out,&serde_json::to_string(e).unwrap());return false } };
    // node 459
// node 520
// node 530
let Command::Op{op,key,seq:raw_seq,value:raw_value}=cmd else { // node 546
error(out,"\"bad_request\"");return false;
 };let op=op.as_ref();let key=key.as_deref().unwrap_or("");let seq=raw_seq.unwrap_or_default();let value=raw_value.unwrap_or_default();
// node 574
if op == "ready" { // node 588
out.push('{');
out.push_str("\"ok\":true");
out.push_str(",\"type\":\"ready\"");
out.push_str(",\"protocol\":1");
out.push('}');
return false;
 }
// node 627
if op == "snapshot" { // node 641
// node 650
// node 686
// node 696
// node 705
// node 788
out.push('{');
out.push_str("\"ok\":true");
out.push_str(",\"type\":\"result\"");
out.push_str(",\"op\":\"snapshot\"");
out.push_str(",\"seq\":");write!(out,"{}",state.seq).unwrap();
out.push_str(",\"count\":");write!(out,"{}",state.rows.len()).unwrap();
out.push_str(",\"items\":");out.push('[');for (pos,(key,row)) in state.rows.iter().enumerate() { if pos!=0 {out.push(',')} out.push('{');
out.push_str("\"key\":");quoted(out,key);
out.push_str(",\"value\":");write!(out,"{}",row.value).unwrap();
out.push_str(",\"version\":");write!(out,"{}",row.version).unwrap();
out.push('}');
 } out.push(']');
out.push_str(",\"checksum\":");out.push('"');kernel_checksum::append(state.rows.iter().map(|(k,r)|(k.as_str(),r.value,r.version)),out);out.push('"');
out.push('}');
return false;
 }
// node 864
if op == "shutdown" { // node 878
out.push('{');
out.push_str("\"ok\":true");
out.push_str(",\"type\":\"shutdown\"");
out.push_str(",\"seq\":");write!(out,"{}",state.seq).unwrap();
out.push_str(",\"count\":");write!(out,"{}",state.rows.len()).unwrap();
out.push_str(",\"checksum\":");out.push('"');kernel_checksum::append(state.rows.iter().map(|(k,r)|(k.as_str(),r.value,r.version)),out);out.push('"');
out.push('}');
return true;
 }
// node 944
if (((op != "add") && (op != "set")) && (op != "del")) && (op != "get") { // node 985
error(out,"\"unknown_op\"");return false;
 }
// node 1013
// node 1023
if !kernel_key::valid(key) { // node 1038
error(out,"\"bad_key\"");return false;
 }
// node 1066
if op == "get" { // node 1080
let found=state.rows.get(key).copied();
// node 1098
if found.is_none() { // node 1109
out.push('{');
out.push_str("\"ok\":true");
out.push_str(",\"type\":\"result\"");
out.push_str(",\"op\":\"get\"");
out.push_str(",\"key\":");quoted(out,key);
out.push_str(",\"exists\":false");
out.push('}');
return false;
 }
// node 1161
out.push('{');
out.push_str("\"ok\":true");
out.push_str(",\"type\":\"result\"");
out.push_str(",\"op\":\"get\"");
out.push_str(",\"key\":");quoted(out,key);
out.push_str(",\"exists\":true");
out.push_str(",\"value\":");write!(out,"{}",found.unwrap().value).unwrap();
out.push_str(",\"version\":");write!(out,"{}",found.unwrap().version).unwrap();
out.push('}');
return false;
 }
// node 1229
// node 1239
if raw_seq.is_none() { // node 1254
error(out,"\"bad_seq\"");return false;
 }
// node 1282
if (op == "add") || (op == "set") { // node 1305
// node 1315
if raw_value.is_none() { // node 1330
error(out,"\"bad_value\"");return false;
 }
 }
// node 1359
if state.seq.checked_add(1)!=Some(seq) { // node 1376
error(out,"\"seq_mismatch\"");return false;
 }
// node 1404
if op == "add" { // node 1418
if state.rows.contains_key(key) { // node 1437
error(out,"\"key_exists\"");return false;
 }
// node 1465
state.rows.insert(key.to_owned(),Row{value,version:1});
// node 1492
state.seq=seq;
// node 1501
out.push('{');
out.push_str("\"ok\":true");
out.push_str(",\"type\":\"result\"");
out.push_str(",\"op\":\"add\"");
out.push_str(",\"key\":");quoted(out,key);
out.push_str(",\"seq\":");write!(out,"{}",seq).unwrap();
out.push_str(",\"value\":");write!(out,"{}",value).unwrap();
out.push_str(",\"version\":1");
out.push_str(",\"count\":");write!(out,"{}",state.rows.len()).unwrap();
out.push('}');
return false;
 }
// node 1574
if op == "set" { // node 1588
let found=state.rows.get(key).copied();
// node 1606
if found.is_none() { // node 1617
error(out,"\"key_missing\"");return false;
 }
// node 1645
let next_version=found.unwrap().version.checked_add(1).unwrap();
// node 1658
state.rows.insert(key.to_owned(),Row{value,version:next_version});
// node 1685
state.seq=seq;
// node 1694
out.push('{');
out.push_str("\"ok\":true");
out.push_str(",\"type\":\"result\"");
out.push_str(",\"op\":\"set\"");
out.push_str(",\"key\":");quoted(out,key);
out.push_str(",\"seq\":");write!(out,"{}",seq).unwrap();
out.push_str(",\"value\":");write!(out,"{}",value).unwrap();
out.push_str(",\"version\":");write!(out,"{}",next_version).unwrap();
out.push_str(",\"count\":");write!(out,"{}",state.rows.len()).unwrap();
out.push('}');
return false;
 }
// node 1767
let found=state.rows.get(key).copied();
// node 1785
if found.is_none() { // node 1796
error(out,"\"key_missing\"");return false;
 }
// node 1824
let deleted_version=found.unwrap().version;
// node 1834
state.rows.remove(key);
// node 1848
state.seq=seq;
// node 1857
out.push('{');
out.push_str("\"ok\":true");
out.push_str(",\"type\":\"result\"");
out.push_str(",\"op\":\"del\"");
out.push_str(",\"key\":");quoted(out,key);
out.push_str(",\"seq\":");write!(out,"{}",seq).unwrap();
out.push_str(",\"deleted_version\":");write!(out,"{}",deleted_version).unwrap();
out.push_str(",\"count\":");write!(out,"{}",state.rows.len()).unwrap();
out.push('}');
return false;

}
