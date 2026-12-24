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
