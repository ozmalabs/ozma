use std::io::{self, BufRead, Read};

// The prompt is independent of the reply. Keep loose indicators even if
// parsing fails to recover a complete enclosing function.
const NEEDLES: [&str; 5] = ["CTXMARK_", "ENDREPLY", "const record_", "sample", "count:"];
const PARTS: [&str; 6] = [
    "```ts\n",
    "const record_",
    "_",
    " = {name:\"sample\", count:",
    "};\n",
    "```\nENDREPLY",
];

#[derive(Default)]
struct Scope {
    end: usize,
    next: usize,
    loops: usize,
    returns: usize,
}

fn main() {
    let mut input = io::stdin().lock();
    let mut size = String::new();
    input.read_line(&mut size).unwrap();
    let mut bytes = vec![0; size.trim().parse().unwrap()];
    input.read_exact(&mut bytes).unwrap();
    let src = std::str::from_utf8(&bytes).unwrap();
    let raw = NEEDLES.map(|s| src.matches(s).count());
    let mut literal = [0; NEEDLES.len()];
    let mut parts = [0; PARTS.len()];
    let mut scopes: Vec<Scope> = Vec::new();
    let (mut functions, mut literals, mut errors, mut missing) = (0, 0, 0, 0);
    let (mut ordered, mut candidates, mut exact) = (0, 0, 0);
    let reference = include_str!("reply.js").trim();
    // Preorder spans; close scopes before visiting siblings, including EOF.
    for line in input.lines().chain(std::iter::once(Ok(format!(
        "end {} {}",
        src.len(),
        src.len()
    )))) {
        let line = line.unwrap();
        let mut fields = line.split_ascii_whitespace();
        let kind = fields.next().unwrap();
        let mut offset = || fields.next().unwrap().parse::<usize>().unwrap();
        let (start, end) = (offset(), offset());
        while scopes.last().is_some_and(|s| s.end <= start) {
            let s = scopes.pop().unwrap();
            if s.next == PARTS.len() {
                ordered += 1;
                if s.loops > 0 && s.returns > 0 {
                    candidates += 1;
                }
            }
        }
        match kind {
            "error" => errors += 1,
            "missing" => missing += 1,
            "fn" => {
                functions += 1;
                exact += usize::from(&src[start..end] == reference);
                scopes.push(Scope {
                    end,
                    ..Scope::default()
                });
            }
            "literal" => {
                literals += 1;
                // Template substitutions are separate nodes. Do not assign
                // their expressions or nested functions to the outer literal.
                let text = &src[start..end];
                for (i, needle) in NEEDLES.iter().enumerate() {
                    literal[i] += text.matches(needle).count();
                }
                let normalized = text
                    .replace("\\n", "\n")
                    .replace("\\\"", "\"")
                    .replace("\\`", "`");
                for (i, part) in PARTS.iter().enumerate() {
                    if normalized == *part {
                        parts[i] += 1;
                        if let Some(s) = scopes.last_mut() {
                            if s.next == i {
                                s.next += 1;
                            }
                        }
                    }
                }
            }
            "loop" | "return" => {
                if let Some(s) = scopes.last_mut() {
                    if kind == "loop" {
                        s.loops += 1;
                    } else {
                        s.returns += 1;
                    }
                }
            }
            "end" => (),
            _ => panic!("unexpected event"),
        }
    }
    println!(
        r#"{{"errors":{errors},"missing":{missing},"functions":{functions},"literal_segments":{literals},"raw":{raw:?},"literal":{literal:?},"parts":{parts:?},"ordered_functions":{ordered},"loop_return_candidates":{candidates},"reference_matches":{exact}}}"#
    );
}
