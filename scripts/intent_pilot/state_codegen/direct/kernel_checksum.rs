use std::fmt::Write;
pub fn append<'a>(rows:impl Iterator<Item=(&'a str,i64,i64)>,out:&mut String){
    let mut hash=14695981039346656037u64;
    let mut text=String::with_capacity(64);
    for (key,value,version) in rows {
        text.clear();write!(text,"{key}:{value}:{version};").unwrap();
        for unit in text.encode_utf16() { hash=(hash ^ u64::from(unit)).wrapping_mul(1099511628211) & 18446744073709551615; }
    }
    write!(out,"{hash:016x}").unwrap();
}