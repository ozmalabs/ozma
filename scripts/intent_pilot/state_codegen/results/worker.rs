#![allow(unused_mut,unused_assignments,unused_variables,unreachable_code)]
// Checked JS value runtime for generated reducer code.
// Standard library only; concatenated ahead of generated functions.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

const SAFE_MIN: i64 = -9_007_199_254_740_991;
const SAFE_MAX: i64 = 9_007_199_254_740_991;

#[derive(Clone)]
pub struct RegexData {
    source: String,
}

#[derive(Clone)]
pub enum V {
    U,
    Null,
    Bool(bool),
    Num(i64),
    Big(u64),
    Str(String),
    Obj(Rc<RefCell<Vec<(String, V)>>>),
    Arr(Rc<RefCell<Vec<V>>>),
    Map(Rc<RefCell<Vec<(V, V)>>>),
    Regex(Rc<RegexData>),
}

fn kind(v: &V) -> &'static str {
    match v {
        V::U => "undefined",
        V::Null => "null",
        V::Bool(_) => "boolean",
        V::Num(_) => "number",
        V::Big(_) => "bigint",
        V::Str(_) => "string",
        V::Obj(_) => "object",
        V::Arr(_) => "array",
        V::Map(_) => "map",
        V::Regex(_) => "regexp",
    }
}

pub fn s(v: &str) -> V {
    V::Str(v.to_string())
}

pub fn obj(fields: Vec<(&str, V)>) -> V {
    let mut out: Vec<(String, V)> = Vec::new();
    for (key, value) in fields {
        if let Some(slot) = out.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
        } else {
            out.push((key.to_string(), value));
        }
    }
    V::Obj(Rc::new(RefCell::new(out)))
}

pub fn arr(items: Vec<V>) -> V {
    V::Arr(Rc::new(RefCell::new(items)))
}

pub fn map() -> V {
    V::Map(Rc::new(RefCell::new(Vec::new())))
}

pub fn pattern(src: &str) -> V {
    // This is the sole anchored ASCII class admitted by the generator.
    assert_eq!(src, "^[A-Za-z0-9_.-]{1,32}$");
    V::Regex(Rc::new(RegexData {
        source: src.to_string(),
    }))
}

fn strict_eq(a: &V, b: &V) -> bool {
    match (a, b) {
        (V::U, V::U) => true,
        (V::Null, V::Null) => true,
        (V::Bool(x), V::Bool(y)) => x == y,
        (V::Num(x), V::Num(y)) => x == y,
        (V::Big(x), V::Big(y)) => x == y,
        (V::Str(x), V::Str(y)) => x == y,
        (V::Obj(x), V::Obj(y)) => Rc::ptr_eq(x, y),
        (V::Arr(x), V::Arr(y)) => Rc::ptr_eq(x, y),
        (V::Map(x), V::Map(y)) => Rc::ptr_eq(x, y),
        (V::Regex(x), V::Regex(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

fn loose_eq(a: &V, b: &V) -> bool {
    if strict_eq(a, b) {
        return true;
    }
    match (a, b) {
        (V::Null, V::U) | (V::U, V::Null) => true,
        (V::Num(n), V::Big(m)) | (V::Big(m), V::Num(n)) => *n >= 0 && (*n as u64) == *m,
        (V::Num(n), V::Str(s)) | (V::Str(s), V::Num(n)) => {
            s.trim().parse::<i64>().map(|x| x == *n).unwrap_or(false)
        }
        _ => false,
    }
}

fn to_js_string(v: &V) -> String {
    match v {
        V::U => "undefined".to_string(),
        V::Null => "null".to_string(),
        V::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        V::Num(n) => n.to_string(),
        V::Big(n) => n.to_string(),
        V::Str(s) => s.clone(),
        V::Arr(a) => {
            let items = a.borrow();
            let mut out = String::new();
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match item {
                    V::U | V::Null => {}
                    other => out.push_str(&to_js_string(other)),
                }
            }
            out
        }
        V::Obj(_) => "[object Object]".to_string(),
        V::Map(_) => "[object Map]".to_string(),
        V::Regex(r) => format!("/{}/", r.source),
    }
}

fn map_find(entries: &[(V, V)], key: &V) -> Option<usize> {
    entries.iter().position(|(k, _)| strict_eq(k, key))
}

fn map_get(entries: &[(V, V)], key: &V) -> V {
    match map_find(entries, key) {
        Some(i) => entries[i].1.clone(),
        None => V::U,
    }
}

pub fn get(v: V, key: &str) -> V {
    match &v {
        V::Obj(o) => o
            .borrow()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.clone())
            .unwrap_or(V::U),
        V::Arr(a) => {
            if key == "length" {
                V::Num(a.borrow().len() as i64)
            } else if let Ok(i) = key.parse::<usize>() {
                a.borrow().get(i).cloned().unwrap_or(V::U)
            } else {
                V::U
            }
        }
        V::Str(st) => {
            if key == "length" {
                V::Num(st.encode_utf16().count() as i64)
            } else if let Ok(i) = key.parse::<usize>() {
                st.encode_utf16()
                    .nth(i)
                    .map(|u| V::Str(String::from_utf16_lossy(&[u])))
                    .unwrap_or(V::U)
            } else {
                V::U
            }
        }
        V::Map(m) => {
            if key == "size" {
                V::Num(m.borrow().len() as i64)
            } else {
                V::U
            }
        }
        V::Regex(r) => {
            if key == "source" {
                V::Str(r.source.clone())
            } else {
                V::U
            }
        }
        other => panic!("unsupported get of {:?} on {}", key, kind(other)),
    }
}

pub fn put(target: V, key: &str, value: V) -> V {
    match &target {
        V::Obj(o) => {
            {
                let mut entries = o.borrow_mut();
                if let Some(slot) = entries.iter_mut().find(|(k, _)| k == key) {
                    slot.1 = value.clone();
                } else {
                    entries.push((key.to_string(), value.clone()));
                }
            }
            value
        }
        V::Arr(a) => {
            if let Ok(i) = key.parse::<usize>() {
                let mut items = a.borrow_mut();
                if i >= items.len() {
                    items.resize(i + 1, V::U);
                }
                items[i] = value.clone();
                value
            } else {
                panic!("unsupported array property put {:?}", key);
            }
        }
        other => panic!("unsupported put of {:?} on {}", key, kind(other)),
    }
}

pub fn index(base: V, key: V) -> V {
    match (&base, &key) {
        (V::Arr(a), V::Num(n)) => {
            if *n >= 0 {
                a.borrow().get(*n as usize).cloned().unwrap_or(V::U)
            } else {
                V::U
            }
        }
        (V::Obj(_), V::Str(k)) => get(base.clone(), k),
        (V::Arr(_), V::Str(k)) => get(base.clone(), k),
        (V::Str(st), V::Num(n)) => {
            if *n >= 0 {
                st.encode_utf16()
                    .nth(*n as usize)
                    .map(|u| V::Str(String::from_utf16_lossy(&[u])))
                    .unwrap_or(V::U)
            } else {
                V::U
            }
        }
        (V::Map(m), k) => map_get(&m.borrow(), k),
        _ => panic!("unsupported index of {} by {}", kind(&base), kind(&key)),
    }
}

fn format_radix(mut n: u64, radix: u32) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut buf = Vec::new();
    let base = radix as u64;
    while n > 0 {
        buf.push(DIGITS[(n % base) as usize]);
        n /= base;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap()
}

pub fn method(recv: V, name: &str, args: Vec<V>) -> V {
    match &recv {
        V::Map(m) => match name {
            "set" => {
                if args.len() != 2 {
                    panic!("Map.set expects 2 arguments");
                }
                let key = args[0].clone();
                let value = args[1].clone();
                {
                    let mut entries = m.borrow_mut();
                    if let Some(i) = map_find(&entries, &key) {
                        entries[i].1 = value;
                    } else {
                        entries.push((key, value));
                    }
                }
                recv.clone()
            }
            "get" => {
                if args.len() != 1 {
                    panic!("Map.get expects 1 argument");
                }
                map_get(&m.borrow(), &args[0])
            }
            "delete" => {
                if args.len() != 1 {
                    panic!("Map.delete expects 1 argument");
                }
                let pos = map_find(&m.borrow(), &args[0]);
                match pos {
                    Some(i) => {
                        m.borrow_mut().remove(i);
                        V::Bool(true)
                    }
                    None => V::Bool(false),
                }
            }
            "has" => {
                if args.len() != 1 {
                    panic!("Map.has expects 1 argument");
                }
                V::Bool(map_find(&m.borrow(), &args[0]).is_some())
            }
            "clear" => {
                m.borrow_mut().clear();
                V::U
            }
            _ => panic!("unsupported Map method {:?}", name),
        },
        V::Arr(a) => match name {
            "push" => {
                let mut items = a.borrow_mut();
                for value in args {
                    items.push(value);
                }
                V::Num(items.len() as i64)
            }
            "sort" => {
                if !args.is_empty() {
                    panic!("unsupported Array.sort comparator");
                }
                let mut snapshot = a.borrow().clone();
                snapshot.sort_by(|x, y| match (x, y) {
                    (V::U, V::U) => Ordering::Equal,
                    (V::U, _) => Ordering::Greater,
                    (_, V::U) => Ordering::Less,
                    _ => utf16_cmp(&to_js_string(x), &to_js_string(y)),
                });
                *a.borrow_mut() = snapshot;
                recv.clone()
            }
            "pop" => a.borrow_mut().pop().unwrap_or(V::U),
            _ => panic!("unsupported Array method {:?}", name),
        },
        V::Str(st) => match name {
            "charCodeAt" => {
                if args.len() != 1 {
                    panic!("String.charCodeAt expects 1 argument");
                }
                let idx = match &args[0] {
                    V::Num(n) if *n >= 0 => *n as usize,
                    _ => panic!("unsupported charCodeAt argument"),
                };
                match st.encode_utf16().nth(idx) {
                    Some(unit) => V::Num(unit as i64),
                    None => V::U,
                }
            }
            "toString" => recv.clone(),
            _ => panic!("unsupported String method {:?}", name),
        },
        V::Big(n) => match name {
            "toString" => {
                let radix = if args.is_empty() {
                    10
                } else {
                    match &args[0] {
                        V::Num(r) if *r >= 2 && *r <= 36 => *r as u32,
                        _ => panic!("unsupported BigInt.toString radix"),
                    }
                };
                V::Str(format_radix(*n, radix))
            }
            _ => panic!("unsupported BigInt method {:?}", name),
        },
        V::Num(n) => match name {
            "toString" => {
                let radix = if args.is_empty() {
                    10
                } else {
                    match &args[0] {
                        V::Num(r) if *r >= 2 && *r <= 36 => *r as u32,
                        _ => panic!("unsupported Number.toString radix"),
                    }
                };
                if radix == 10 {
                    V::Str(n.to_string())
                } else {
                    let negative = *n < 0;
                    let text = format_radix((*n).unsigned_abs(), radix);
                    if negative {
                        V::Str(format!("-{}", text))
                    } else {
                        V::Str(text)
                    }
                }
            }
            _ => panic!("unsupported Number method {:?}", name),
        },
        V::Regex(_) => match name {
            "test" => {
                if args.len() != 1 {
                    panic!("RegExp.test expects 1 argument");
                }
                let text = match &args[0] {
                    V::Str(st) => st.clone(),
                    other => to_js_string(other),
                };
                V::Bool(
                    (1..=32).contains(&text.len())
                        && text
                            .bytes()
                            .all(|ch| ch.is_ascii_alphanumeric() || b"_.-".contains(&ch)),
                )
            }
            _ => panic!("unsupported RegExp method {:?}", name),
        },
        other => panic!("unsupported method {:?} on {}", name, kind(other)),
    }
}

pub fn entries(v: V) -> Vec<(V, V)> {
    match &v {
        V::Map(m) => m
            .borrow()
            .iter()
            .map(|(key, value)| (value.clone(), key.clone()))
            .collect(),
        V::Obj(o) => o
            .borrow()
            .iter()
            .map(|(key, value)| (value.clone(), V::Str(key.clone())))
            .collect(),
        V::Arr(a) => a
            .borrow()
            .iter()
            .enumerate()
            .map(|(i, value)| (value.clone(), V::Num(i as i64)))
            .collect(),
        other => panic!("unsupported entries on {}", kind(other)),
    }
}

fn utf16_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.encode_utf16();
    let mut ib = b.encode_utf16();
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
            }
        }
    }
}

fn compare_vals(a: &V, b: &V) -> Ordering {
    match (a, b) {
        (V::Num(x), V::Num(y)) => x.cmp(y),
        (V::Big(x), V::Big(y)) => x.cmp(y),
        (V::Str(x), V::Str(y)) => utf16_cmp(x, y),
        (V::Num(x), V::Big(y)) => {
            if *x < 0 {
                Ordering::Less
            } else {
                (*x as u64).cmp(y)
            }
        }
        (V::Big(x), V::Num(y)) => {
            if *y < 0 {
                Ordering::Greater
            } else {
                x.cmp(&(*y as u64))
            }
        }
        _ => panic!("unsupported comparison between {} and {}", kind(a), kind(b)),
    }
}

pub fn binary(op: &str, a: V, b: V) -> V {
    match op {
        "===" => V::Bool(strict_eq(&a, &b)),
        "!==" => V::Bool(!strict_eq(&a, &b)),
        "==" => V::Bool(loose_eq(&a, &b)),
        "!=" => V::Bool(!loose_eq(&a, &b)),
        "+" => {
            if matches!(a, V::Str(_)) || matches!(b, V::Str(_)) {
                let mut out = to_js_string(&a);
                out.push_str(&to_js_string(&b));
                return V::Str(out);
            }
            match (a, b) {
                (V::Num(x), V::Num(y)) => V::Num(x.checked_add(y).expect("number overflow")),
                (V::Big(x), V::Big(y)) => V::Big(x.wrapping_add(y)),
                (x, y) => panic!("unsupported + between {} and {}", kind(&x), kind(&y)),
            }
        }
        "-" => match (a, b) {
            (V::Num(x), V::Num(y)) => V::Num(x.checked_sub(y).expect("number overflow")),
            (V::Big(x), V::Big(y)) => V::Big(x.wrapping_sub(y)),
            (x, y) => panic!("unsupported - between {} and {}", kind(&x), kind(&y)),
        },
        "*" => match (a, b) {
            (V::Num(x), V::Num(y)) => V::Num(x.checked_mul(y).expect("number overflow")),
            (V::Big(x), V::Big(y)) => V::Big(x.wrapping_mul(y)),
            (x, y) => panic!("unsupported * between {} and {}", kind(&x), kind(&y)),
        },
        "/" => match (a, b) {
            (V::Num(x), V::Num(y)) => {
                if y == 0 || x % y != 0 {
                    panic!("unsupported non-integer number division");
                }
                V::Num(x / y)
            }
            (V::Big(x), V::Big(y)) => {
                if y == 0 {
                    panic!("division by zero");
                }
                V::Big(x / y)
            }
            (x, y) => panic!("unsupported / between {} and {}", kind(&x), kind(&y)),
        },
        "%" => match (a, b) {
            (V::Num(x), V::Num(y)) => {
                if y == 0 {
                    panic!("division by zero");
                }
                V::Num(x % y)
            }
            (V::Big(x), V::Big(y)) => {
                if y == 0 {
                    panic!("division by zero");
                }
                V::Big(x % y)
            }
            (x, y) => panic!("unsupported % between {} and {}", kind(&x), kind(&y)),
        },
        "&" => match (a, b) {
            (V::Big(x), V::Big(y)) => V::Big(x & y),
            (V::Num(x), V::Num(y)) => V::Num(x & y),
            (x, y) => panic!("unsupported & between {} and {}", kind(&x), kind(&y)),
        },
        "|" => match (a, b) {
            (V::Big(x), V::Big(y)) => V::Big(x | y),
            (V::Num(x), V::Num(y)) => V::Num(x | y),
            (x, y) => panic!("unsupported | between {} and {}", kind(&x), kind(&y)),
        },
        "^" => match (a, b) {
            (V::Big(x), V::Big(y)) => V::Big(x ^ y),
            (V::Num(x), V::Num(y)) => V::Num(x ^ y),
            (x, y) => panic!("unsupported ^ between {} and {}", kind(&x), kind(&y)),
        },
        "<<" => match (a, b) {
            (V::Big(x), V::Big(y)) => V::Big(if y >= 64 { 0 } else { x << (y as u32) }),
            (x, y) => panic!("unsupported << between {} and {}", kind(&x), kind(&y)),
        },
        ">>" => match (a, b) {
            (V::Big(x), V::Big(y)) => V::Big(if y >= 64 { 0 } else { x >> (y as u32) }),
            (x, y) => panic!("unsupported >> between {} and {}", kind(&x), kind(&y)),
        },
        "<" => V::Bool(compare_vals(&a, &b) == Ordering::Less),
        "<=" => V::Bool(compare_vals(&a, &b) != Ordering::Greater),
        ">" => V::Bool(compare_vals(&a, &b) == Ordering::Greater),
        ">=" => V::Bool(compare_vals(&a, &b) != Ordering::Less),
        "&&" => {
            if truth(&a) {
                b
            } else {
                a
            }
        }
        "||" => {
            if truth(&a) {
                a
            } else {
                b
            }
        }
        "??" => match a {
            V::U | V::Null => b,
            other => other,
        },
        _ => panic!("unsupported binary operator {:?}", op),
    }
}

pub fn unary(op: &str, v: V) -> V {
    match op {
        "typeof" => V::Str(
            match &v {
                V::U => "undefined",
                V::Null => "object",
                V::Bool(_) => "boolean",
                V::Num(_) => "number",
                V::Big(_) => "bigint",
                V::Str(_) => "string",
                V::Obj(_) | V::Arr(_) | V::Map(_) | V::Regex(_) => "object",
            }
            .to_string(),
        ),
        "!" => V::Bool(!truth(&v)),
        "-" => match v {
            V::Num(n) => V::Num(n.checked_neg().expect("number overflow")),
            other => panic!("unsupported unary - on {}", kind(&other)),
        },
        "+" => match v {
            V::Num(n) => V::Num(n),
            other => panic!("unsupported unary + on {}", kind(&other)),
        },
        "~" => match v {
            V::Big(n) => V::Big(!n),
            V::Num(n) => V::Num(!n),
            other => panic!("unsupported unary ~ on {}", kind(&other)),
        },
        "void" => V::U,
        _ => panic!("unsupported unary operator {:?}", op),
    }
}

pub fn truth(v: &V) -> bool {
    match v {
        V::U | V::Null => false,
        V::Bool(b) => *b,
        V::Num(n) => *n != 0,
        V::Big(n) => *n != 0,
        V::Str(s) => !s.is_empty(),
        V::Obj(_) | V::Arr(_) | V::Map(_) | V::Regex(_) => true,
    }
}

fn parse_bigint_str(text: &str) -> u64 {
    let t = text.trim();
    if t.is_empty() {
        return 0;
    }
    let (negative, body) = if let Some(rest) = t.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = t.strip_prefix('+') {
        (false, rest)
    } else {
        (false, t)
    };
    if negative {
        panic!("negative BigInt unsupported");
    }
    let value = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        u64::from_str_radix(oct, 8).ok()
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        u64::from_str_radix(bin, 2).ok()
    } else {
        u64::from_str_radix(body, 10).ok()
    };
    value.unwrap_or_else(|| panic!("invalid BigInt string {:?}", text))
}

pub fn builtin(name: &str, args: Vec<V>) -> V {
    match name {
        "Number.isSafeInteger" => {
            if args.len() != 1 {
                panic!("Number.isSafeInteger expects 1 argument");
            }
            let ok = match &args[0] {
                V::Num(n) => *n >= SAFE_MIN && *n <= SAFE_MAX,
                _ => false,
            };
            V::Bool(ok)
        }
        "Array.isArray" => {
            if args.len() != 1 {
                panic!("Array.isArray expects 1 argument");
            }
            V::Bool(matches!(&args[0], V::Arr(_)))
        }
        "BigInt" => {
            if args.len() != 1 {
                panic!("BigInt expects 1 argument");
            }
            let n = match &args[0] {
                V::Num(n) if *n >= 0 => *n as u64,
                V::Num(_) => panic!("negative BigInt unsupported"),
                V::Big(n) => *n,
                V::Bool(b) => {
                    if *b {
                        1
                    } else {
                        0
                    }
                }
                V::Str(text) => parse_bigint_str(text),
                other => panic!("unsupported BigInt argument {}", kind(other)),
            };
            V::Big(n)
        }
        _ => panic!("unsupported builtin {:?}", name),
    }
}

fn encode_str(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn encode_into(v: &V, out: &mut String) {
    match v {
        V::U | V::Null => out.push_str("null"),
        V::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        V::Num(n) => out.push_str(&n.to_string()),
        V::Big(n) => out.push_str(&n.to_string()),
        V::Str(s) => encode_str(s, out),
        V::Arr(a) => {
            out.push('[');
            let items = a.borrow();
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if matches!(item, V::U) {
                    out.push_str("null");
                } else {
                    encode_into(item, out);
                }
            }
            out.push(']');
        }
        V::Obj(o) => {
            out.push('{');
            let entries = o.borrow();
            let mut first = true;
            for (key, value) in entries.iter() {
                if matches!(value, V::U) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                encode_str(key, out);
                out.push(':');
                encode_into(value, out);
            }
            out.push('}');
        }
        V::Map(_) => out.push_str("{}"),
        V::Regex(_) => out.push_str("{}"),
    }
}

pub fn encode(v: &V) -> String {
    let mut out = String::new();
    encode_into(v, &mut out);
    out
}

thread_local!{static STEPS:std::cell::Cell<u64>=const{std::cell::Cell::new(0)};}
fn tick(){STEPS.with(|x|{assert!(x.get()<100_000_000);x.set(x.get()+1);});}
fn constant10()->V{pattern("^[A-Za-z0-9_.-]{1,32}$")}
fn constant20()->V{unary("-",V::Num(9007199254740991))}
fn constant29()->V{V::Num(9007199254740991)}
fn f33()->V{
tick();
// graph node 41
return obj(vec![("seq",V::Num(0)),("rows",map())]);
V::U}
fn f61(mut v67:V)->V{
tick();
// graph node 71
return obj(vec![("ok",V::Bool(false)),("type",s("error")),("code",v67.clone())]);
V::U}
fn f94(mut v100:V)->V{
tick();
// graph node 104
return {let tmp=binary("===",unary("typeof",v100.clone()),s("string"));if truth(&tmp)==true{method(constant10(),"test",vec![v100.clone()])}else{tmp}};
V::U}
fn f127(mut v133:V)->V{
tick();
// graph node 137
return {let tmp={let tmp={let tmp=binary("===",unary("typeof",v133.clone()),s("number"));if truth(&tmp)==true{builtin("Number.isSafeInteger",vec![v133.clone()])}else{tmp}};if truth(&tmp)==true{binary(">=",v133.clone(),constant20())}else{tmp}};if truth(&tmp)==true{binary("<=",v133.clone(),constant29())}else{tmp}};
V::U}
fn f172(mut v178:V)->V{
tick();
let mut v185=V::U;
let mut v237=V::U;
let mut v244=V::U;
let mut v251=V::U;
let mut v261=V::U;
let mut v282=V::U;
let mut v293=V::U;
let mut v308=V::U;
let mut v348=V::U;
let mut v404=V::U;
// graph node 182
v185=arr(vec![]);
// graph node 192
for (v204,v207) in entries(v178.clone()){tick();// graph node 212
method(v185.clone(),"push",vec![v207.clone()]);
}
// graph node 225
method(v185.clone(),"sort",vec![]);
// graph node 234
v237=V::Big(14695981039346656037);
// graph node 241
v244=V::Big(1099511628211);
// graph node 248
v251=V::Big(18446744073709551615);
// graph node 255
// graph node 258
v261=V::Num(0);
while truth(&binary("<",v261.clone(),get(v185.clone(),"length"))){tick();// graph node 279
v282=index(v185.clone(),v261.clone());
// graph node 290
v293=method(v178.clone(),"get",vec![v282.clone()]);
// graph node 305
v308=binary("+",binary("+",binary("+",binary("+",binary("+",v282.clone(),s(":")),get(v293.clone(),"value")),s(":")),get(v293.clone(),"version")),s(";"));
// graph node 342
// graph node 345
v348=V::Num(0);
while truth(&binary("<",v348.clone(),get(v308.clone(),"length"))){tick();// graph node 367
v237=binary("^",v237.clone(),builtin("BigInt",vec![method(v308.clone(),"charCodeAt",vec![v348.clone()])]));
// graph node 386
v237=binary("&",binary("*",v237.clone(),v244.clone()),v251.clone());
// graph node 360
v348=binary("+",v348.clone(),V::Num(1));
}
// graph node 273
v261=binary("+",v261.clone(),V::Num(1));
}
// graph node 401
v404=method(v237.clone(),"toString",vec![V::Num(16)]);
// graph node 416
while truth(&binary("<",get(v404.clone(),"length"),V::Num(16))){tick();// graph node 431
v404=binary("+",s("0"),v404.clone());
}
// graph node 442
return v404.clone();
V::U}
fn f446(mut v452:V,mut v455:V)->V{
tick();
let mut v523=V::U;
let mut v644=V::U;
let mut v699=V::U;
let mut v711=V::U;
let mut v732=V::U;
let mut v1016=V::U;
let mut v1083=V::U;
let mut v1232=V::U;
let mut v1308=V::U;
let mut v1591=V::U;
let mut v1648=V::U;
let mut v1770=V::U;
let mut v1827=V::U;
// graph node 459
if truth(&{let tmp={let tmp=binary("===",v455.clone(),V::Null);if truth(&tmp)==false{binary("!==",unary("typeof",v455.clone()),s("object"))}else{tmp}};if truth(&tmp)==false{builtin("Array.isArray",vec![v455.clone()])}else{tmp}}){// graph node 492
return obj(vec![("state",v452.clone()),("reply",f61(s("bad_request"))),("stop",V::Bool(false))]);
}
// graph node 520
v523=get(v455.clone(),"op");
// graph node 530
if truth(&binary("!==",unary("typeof",v523.clone()),s("string"))){// graph node 546
return obj(vec![("state",v452.clone()),("reply",f61(s("bad_request"))),("stop",V::Bool(false))]);
}
// graph node 574
if truth(&binary("===",v523.clone(),s("ready"))){// graph node 588
return obj(vec![("state",v452.clone()),("reply",obj(vec![("ok",V::Bool(true)),("type",s("ready")),("protocol",V::Num(1))])),("stop",V::Bool(false))]);
}
// graph node 627
if truth(&binary("===",v523.clone(),s("snapshot"))){// graph node 641
v644=arr(vec![]);
// graph node 651
for (v666,v669) in entries(get(v452.clone(),"rows")){tick();// graph node 674
method(v644.clone(),"push",vec![v669.clone()]);
}
// graph node 687
method(v644.clone(),"sort",vec![]);
// graph node 696
v699=arr(vec![]);
// graph node 705
// graph node 708
v711=V::Num(0);
while truth(&binary("<",v711.clone(),get(v644.clone(),"length"))){tick();// graph node 729
v732=method(get(v452.clone(),"rows"),"get",vec![index(v644.clone(),v711.clone())]);
// graph node 752
method(v699.clone(),"push",vec![obj(vec![("key",index(v644.clone(),v711.clone())),("value",get(v732.clone(),"value")),("version",get(v732.clone(),"version"))])]);
// graph node 723
v711=binary("+",v711.clone(),V::Num(1));
}
// graph node 788
return obj(vec![("state",v452.clone()),("reply",obj(vec![("ok",V::Bool(true)),("type",s("result")),("op",s("snapshot")),("seq",get(v452.clone(),"seq")),("count",get(v699.clone(),"length")),("items",v699.clone()),("checksum",f172(get(v452.clone(),"rows")))])),("stop",V::Bool(false))]);
}
// graph node 864
if truth(&binary("===",v523.clone(),s("shutdown"))){// graph node 878
return obj(vec![("state",v452.clone()),("reply",obj(vec![("ok",V::Bool(true)),("type",s("shutdown")),("seq",get(v452.clone(),"seq")),("count",get(get(v452.clone(),"rows"),"size")),("checksum",f172(get(v452.clone(),"rows")))])),("stop",V::Bool(true))]);
}
// graph node 944
if truth(&{let tmp={let tmp={let tmp=binary("!==",v523.clone(),s("add"));if truth(&tmp)==true{binary("!==",v523.clone(),s("set"))}else{tmp}};if truth(&tmp)==true{binary("!==",v523.clone(),s("del"))}else{tmp}};if truth(&tmp)==true{binary("!==",v523.clone(),s("get"))}else{tmp}}){// graph node 985
return obj(vec![("state",v452.clone()),("reply",f61(s("unknown_op"))),("stop",V::Bool(false))]);
}
// graph node 1013
v1016=get(v455.clone(),"key");
// graph node 1023
if truth(&unary("!",f94(v1016.clone()))){// graph node 1038
return obj(vec![("state",v452.clone()),("reply",f61(s("bad_key"))),("stop",V::Bool(false))]);
}
// graph node 1066
if truth(&binary("===",v523.clone(),s("get"))){// graph node 1080
v1083=method(get(v452.clone(),"rows"),"get",vec![v1016.clone()]);
// graph node 1098
if truth(&binary("===",v1083.clone(),V::U)){// graph node 1109
return obj(vec![("state",v452.clone()),("reply",obj(vec![("ok",V::Bool(true)),("type",s("result")),("op",s("get")),("key",v1016.clone()),("exists",V::Bool(false))])),("stop",V::Bool(false))]);
}
// graph node 1161
return obj(vec![("state",v452.clone()),("reply",obj(vec![("ok",V::Bool(true)),("type",s("result")),("op",s("get")),("key",v1016.clone()),("exists",V::Bool(true)),("value",get(v1083.clone(),"value")),("version",get(v1083.clone(),"version"))])),("stop",V::Bool(false))]);
}
// graph node 1229
v1232=get(v455.clone(),"seq");
// graph node 1239
if truth(&unary("!",f127(v1232.clone()))){// graph node 1254
return obj(vec![("state",v452.clone()),("reply",f61(s("bad_seq"))),("stop",V::Bool(false))]);
}
// graph node 1282
if truth(&{let tmp=binary("===",v523.clone(),s("add"));if truth(&tmp)==false{binary("===",v523.clone(),s("set"))}else{tmp}}){// graph node 1305
v1308=get(v455.clone(),"value");
// graph node 1315
if truth(&unary("!",f127(v1308.clone()))){// graph node 1330
return obj(vec![("state",v452.clone()),("reply",f61(s("bad_value"))),("stop",V::Bool(false))]);
}
}
// graph node 1359
if truth(&binary("!==",v1232.clone(),binary("+",get(v452.clone(),"seq"),V::Num(1)))){// graph node 1376
return obj(vec![("state",v452.clone()),("reply",f61(s("seq_mismatch"))),("stop",V::Bool(false))]);
}
// graph node 1404
if truth(&binary("===",v523.clone(),s("add"))){// graph node 1418
if truth(&method(get(v452.clone(),"rows"),"has",vec![v1016.clone()])){// graph node 1437
return obj(vec![("state",v452.clone()),("reply",f61(s("key_exists"))),("stop",V::Bool(false))]);
}
// graph node 1466
method(get(v452.clone(),"rows"),"set",vec![v1016.clone(),obj(vec![("value",v1308.clone()),("version",V::Num(1))])]);
// graph node 1493
put(v452.clone(),"seq",v1232.clone());
// graph node 1501
return obj(vec![("state",v452.clone()),("reply",obj(vec![("ok",V::Bool(true)),("type",s("result")),("op",s("add")),("key",v1016.clone()),("seq",v1232.clone()),("value",v1308.clone()),("version",V::Num(1)),("count",get(get(v452.clone(),"rows"),"size"))])),("stop",V::Bool(false))]);
}
// graph node 1574
if truth(&binary("===",v523.clone(),s("set"))){// graph node 1588
v1591=method(get(v452.clone(),"rows"),"get",vec![v1016.clone()]);
// graph node 1606
if truth(&binary("===",v1591.clone(),V::U)){// graph node 1617
return obj(vec![("state",v452.clone()),("reply",f61(s("key_missing"))),("stop",V::Bool(false))]);
}
// graph node 1645
v1648=binary("+",get(v1591.clone(),"version"),V::Num(1));
// graph node 1659
method(get(v452.clone(),"rows"),"set",vec![v1016.clone(),obj(vec![("value",v1308.clone()),("version",v1648.clone())])]);
// graph node 1686
put(v452.clone(),"seq",v1232.clone());
// graph node 1694
return obj(vec![("state",v452.clone()),("reply",obj(vec![("ok",V::Bool(true)),("type",s("result")),("op",s("set")),("key",v1016.clone()),("seq",v1232.clone()),("value",v1308.clone()),("version",v1648.clone()),("count",get(get(v452.clone(),"rows"),"size"))])),("stop",V::Bool(false))]);
}
// graph node 1767
v1770=method(get(v452.clone(),"rows"),"get",vec![v1016.clone()]);
// graph node 1785
if truth(&binary("===",v1770.clone(),V::U)){// graph node 1796
return obj(vec![("state",v452.clone()),("reply",f61(s("key_missing"))),("stop",V::Bool(false))]);
}
// graph node 1824
v1827=get(v1770.clone(),"version");
// graph node 1835
method(get(v452.clone(),"rows"),"delete",vec![v1016.clone()]);
// graph node 1849
put(v452.clone(),"seq",v1232.clone());
// graph node 1857
return obj(vec![("state",v452.clone()),("reply",obj(vec![("ok",V::Bool(true)),("type",s("result")),("op",s("del")),("key",v1016.clone()),("seq",v1232.clone()),("deleted_version",v1827.clone()),("count",get(get(v452.clone(),"rows"),"size"))])),("stop",V::Bool(false))]);
V::U}
use f33 as init;use f446 as step;use f61 as bad_frame;
// The host owns JSON framing and syntax errors. The generated functions own
// the application state, command semantics and all result/error records.
fn input_value(x: &serde_json::Value) -> V {
    use serde_json::Value as J;
    match x {
        J::Null => V::Null,
        J::Bool(b) => V::Bool(*b),
        J::String(text) => s(text),
        // The domain admits integer inputs. A fractional number in a negative
        // fixture cannot pass Number.isSafeInteger; keep its numeric type.
        J::Number(n) => V::Num(
            n.as_i64()
                .or_else(|| {
                    n.as_f64()
                        .filter(|x| x.fract() == 0.0 && x.abs() <= SAFE_MAX as f64)
                        .map(|x| x as i64)
                })
                .unwrap_or(i64::MAX),
        ),
        J::Array(xs) => arr(xs.iter().map(input_value).collect()),
        J::Object(xs) => obj(xs
            .iter()
            .map(|(k, v)| (k.as_str(), input_value(v)))
            .collect()),
    }
}
fn main() {
    use std::io::{BufRead, Write};
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut state = init();
    let welcome = step(state.clone(), obj(vec![("op", s("ready"))]));
    writeln!(out, "{}", encode(&get(welcome, "reply"))).unwrap();
    out.flush().unwrap();
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        if line.len() > 4096 {
            panic!("frame budget")
        }
        let command = serde_json::from_str::<serde_json::Value>(&line);
        let (reply, stop) = match command {
            Ok(cmd) => {
                let outcome = step(state, input_value(&cmd));
                state = get(outcome.clone(), "state");
                (get(outcome.clone(), "reply"), truth(&get(outcome, "stop")))
            }
            Err(_) => (
                bad_frame(s(if line.trim().is_empty() {
                    "empty_line"
                } else {
                    "bad_json"
                })),
                false,
            ),
        };
        writeln!(out, "{}", encode(&reply)).unwrap();
        out.flush().unwrap();
        if stop {
            break;
        }
    }
}
