use std::io::{BufRead, Read, Write};
fn main() {
    let mut input = std::io::stdin().lock();
    let mut output = std::io::BufWriter::new(std::io::stdout().lock());
    let mut table = kernel_store::Store::new();
    let mut line = String::new();
    for _ in 0..65536 {
        line.clear();
        if input.by_ref().take(513).read_line(&mut line).unwrap() == 0 {
            return;
        }
        assert!(line.len() <= 512 && line.ends_with('\n'));
        let event: Vec<serde_json::Value> = serde_json::from_str(&line).unwrap();
        let num = |i: usize| event[i].as_i64().expect("integer");
        match (num(0), event.len()) {
            (0, 4) => {
                let tags = event[3]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_i64().unwrap())
                    .collect();
                assert!(table.put(num(1), num(2), tags));
                writeln!(output, "{}", table.len()).unwrap()
            }
            (1, 2) => {
                assert!((0..=kernel_store::MAX_ID).contains(&num(1)));
                table.remove(num(1));
                writeln!(output, "{}", table.len()).unwrap()
            }
            (2, 4) => {
                let (min, tag, limit) = (num(1), num(2), num(3));
                assert!(
                    (-1000000..=1000000).contains(&min)
                        && (0..=1000).contains(&tag)
                        && (0..=256).contains(&limit)
                );
                let items =
                    kernel_view::project(table.rows(), min, tag, limit as usize, DESC, FACTOR);
                serde_json::to_writer(&mut output, &items).unwrap();
                writeln!(output).unwrap()
            }
            _ => panic!("event shape"),
        }
        output.flush().unwrap();
    }
    assert!(input.fill_buf().unwrap().is_empty());
}
