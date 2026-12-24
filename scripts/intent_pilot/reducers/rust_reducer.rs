// Pure, DOM-free edit/delete/add reducer. One source builds as a native CLI
// and as a direct wasm32 module (no imports):
//   rustc -O rust_reducer.rs -o build/reducer-native
//   rustc --target wasm32-unknown-unknown -O --crate-type cdylib \
//     -C panic=abort -C lto -C codegen-units=1 -C strip=symbols \
//     rust_reducer.rs -o build/reducer.wasm
use std::fmt::Write as _;

#[derive(Clone)]
struct Row {
    id: u32,
    rev: u32,
    text: String,
}

enum Event {
    Edit { id: u32, rev: u32, text: String },
    Delete { id: u32 },
    Add { id: u32, rev: u32, text: String },
}

struct Batch {
    label: String,
    events: Vec<Event>,
}

struct Fixture {
    rows: Vec<Row>,
    batches: Vec<Batch>,
}

fn parse_u32(s: &str, what: &str) -> Result<u32, String> {
    s.parse::<u32>().map_err(|_| format!("bad {what}: {s}"))
}

fn parse(input: &str) -> Result<Fixture, String> {
    let mut rows = Vec::new();
    let mut batches: Vec<Batch> = Vec::new();
    for (n, raw) in input.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let t: Vec<&str> = line.split_whitespace().collect();
        match t[0] {
            "ROW" => {
                if t.len() != 4 {
                    return Err(format!("line {}: bad ROW", n + 1));
                }
                rows.push(Row {
                    id: parse_u32(t[1], "id")?,
                    rev: parse_u32(t[2], "rev")?,
                    text: t[3].to_string(),
                });
            }
            "BATCH" => {
                if t.len() != 2 {
                    return Err(format!("line {}: bad BATCH", n + 1));
                }
                batches.push(Batch {
                    label: t[1].to_string(),
                    events: Vec::new(),
                });
            }
            "EDIT" | "DELETE" | "ADD" => {
                let batch = batches
                    .last_mut()
                    .ok_or_else(|| format!("line {}: event before BATCH", n + 1))?;
                if t[0] == "DELETE" {
                    if t.len() != 3 {
                        return Err(format!("line {}: bad DELETE", n + 1));
                    }
                    parse_u32(t[1], "seq")?;
                    batch.events.push(Event::Delete {
                        id: parse_u32(t[2], "id")?,
                    });
                } else {
                    if t.len() != 5 {
                        return Err(format!("line {}: bad {}", n + 1, t[0]));
                    }
                    parse_u32(t[1], "seq")?;
                    let id = parse_u32(t[2], "id")?;
                    let rev = parse_u32(t[3], "rev")?;
                    let text = t[4].to_string();
                    if t[0] == "EDIT" {
                        batch.events.push(Event::Edit { id, rev, text });
                    } else {
                        batch.events.push(Event::Add { id, rev, text });
                    }
                }
            }
            other => return Err(format!("line {}: unknown {other}", n + 1)),
        }
    }
    Ok(Fixture { rows, batches })
}

fn reduce(input: &str) -> Result<String, String> {
    let fx = parse(input)?;
    let mut out = String::new();
    for batch in &fx.batches {
        let mut rows = fx.rows.clone();
        let mut applied = 0u32;
        let mut ignored = 0u32;
        for ev in &batch.events {
            match ev {
                Event::Edit { id, rev, text } => {
                    if let Some(r) = rows.iter_mut().find(|r| r.id == *id) {
                        r.rev = *rev;
                        r.text = text.clone();
                        applied += 1;
                    } else {
                        ignored += 1;
                    }
                }
                Event::Delete { id } => {
                    if let Some(pos) = rows.iter().position(|r| r.id == *id) {
                        rows.remove(pos);
                        applied += 1;
                    } else {
                        ignored += 1;
                    }
                }
                Event::Add { id, rev, text } => {
                    if rows.iter().any(|r| r.id == *id) {
                        ignored += 1;
                    } else {
                        rows.push(Row { id: *id, rev: *rev, text: text.clone() });
                        applied += 1;
                    }
                }
            }
        }
        write!(
            out,
            "BATCH {} rows={} applied={} ignored={} state=",
            batch.label,
            rows.len(),
            applied,
            ignored
        )
        .unwrap();
        if rows.is_empty() {
            out.push('-');
        } else {
            for (i, r) in rows.iter().enumerate() {
                if i > 0 {
                    out.push(';');
                }
                write!(out, "{}:{}:{}", r.id, r.rev, r.text).unwrap();
            }
        }
        out.push('\n');
    }
    Ok(out)
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::reduce;
    use std::ptr::addr_of_mut;

    const INPUT_CAP: usize = 32 * 1024;
    const OUTPUT_CAP: usize = 64 * 1024;
    static mut INPUT: [u8; INPUT_CAP] = [0; INPUT_CAP];
    static mut OUTPUT: [u8; OUTPUT_CAP] = [0; OUTPUT_CAP];

    #[no_mangle]
    pub extern "C" fn input_ptr() -> *mut u8 {
        addr_of_mut!(INPUT) as *mut u8
    }

    #[no_mangle]
    pub extern "C" fn input_cap() -> usize {
        INPUT_CAP
    }

    #[no_mangle]
    pub extern "C" fn output_ptr() -> *mut u8 {
        addr_of_mut!(OUTPUT) as *mut u8
    }

    fn copy_out(bytes: &[u8]) -> usize {
        if bytes.len() > OUTPUT_CAP {
            return u32::MAX as usize;
        }
        unsafe {
            let dst = addr_of_mut!(OUTPUT) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        }
        bytes.len()
    }

    /// Reads UTF-8 from INPUT[..len] and writes canonical output to OUTPUT.
    /// Returns output length, or u32::MAX on error (message in OUTPUT).
    #[no_mangle]
    pub extern "C" fn run(len: usize) -> usize {
        if len > INPUT_CAP {
            return copy_out(b"ERR input exceeds cap");
        }
        let bytes = unsafe { std::slice::from_raw_parts(addr_of_mut!(INPUT) as *const u8, len) };
        let result = match std::str::from_utf8(bytes) {
            Ok(text) => reduce(text),
            Err(_) => Err("ERR input is not UTF-8".to_string()),
        };
        match result {
            Ok(out) => copy_out(out.as_bytes()),
            Err(e) => {
                let msg = format!("ERR {e}");
                copy_out(msg.as_bytes());
                u32::MAX as usize
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    use std::time::Instant;
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: reducer-native <input> [--bench N]");
        std::process::exit(2);
    }
    let input = match std::fs::read_to_string(&args[0]) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("read error: {e}");
            std::process::exit(2);
        }
    };
    let mut bench = 0usize;
    if args.get(1).map(String::as_str) == Some("--bench") {
        bench = match args.get(2).and_then(|s| s.parse::<usize>().ok()) {
            Some(n) if n >= 1 => n,
            _ => {
                eprintln!("bad --bench count");
                std::process::exit(2);
            }
        };
    }
    if bench > 0 {
        let start = Instant::now();
        let mut out = String::new();
        for _ in 0..bench {
            out = match reduce(&input) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("reduce error: {e}");
                    std::process::exit(1);
                }
            };
        }
        let ns = start.elapsed().as_nanos();
        eprintln!("bench_ns={ns} iterations={bench}");
        print!("{out}");
    } else {
        match reduce(&input) {
            Ok(out) => print!("{out}"),
            Err(e) => {
                eprintln!("reduce error: {e}");
                std::process::exit(1);
            }
        }
    }
}
