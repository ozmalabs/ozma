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
