use std::io::Write;
use std::process::{Command, Stdio};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_intent-pilot-view")
}

fn run(args: &[&str], stdin: &str) -> std::process::Output {
    let mut child = Command::new(binary())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn renderer");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for renderer")
}

const FIVE: &str = r#"[
  {"tenant":"demo","channel":"a","seq":0,"rows":[
    {"id":3,"revision":1,"author":"Ada","text":"a-3"},
    {"id":4,"revision":1,"author":"Ada","text":"a-4"}],"next":"older"},
  {"tenant":"demo","channel":"a","seq":0,"rows":[
    {"id":1,"revision":1,"author":"Ada","text":"a-1"},
    {"id":2,"revision":1,"author":"Ada","text":"a-2"},
    {"id":3,"revision":1,"author":"Ada","text":"a-3"},
    {"id":4,"revision":1,"author":"Ada","text":"a-4"}],"next":null},
  {"tenant":"demo","channel":"a","seq":3,"rows":[
    {"id":1,"revision":1,"author":"Ada","text":"a-1"},
    {"id":2,"revision":1,"author":"Ada","text":"a-2"},
    {"id":3,"revision":2,"author":"Ada","text":"a-3-edited"},
    {"id":5,"revision":1,"author":"Ada","text":"a-5"}],"next":null},
  {"tenant":"demo","channel":"b","seq":0,"rows":[
    {"id":3,"revision":1,"author":"Ada","text":"b-3"},
    {"id":4,"revision":1,"author":"Ada","text":"b-4"}],"next":"older"},
  {"tenant":"demo","channel":"a","seq":3,"rows":[
    {"id":1,"revision":1,"author":"Ada","text":"a-1"},
    {"id":2,"revision":1,"author":"Ada","text":"a-2"},
    {"id":3,"revision":2,"author":"Ada","text":"a-3-edited"},
    {"id":5,"revision":1,"author":"Ada","text":"a-5"}],"next":null}
]"#;

#[test]
fn cli_renders_five_frames_with_height_two() {
    let output = run(&["--height", "2"], FIVE);
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.iter().filter(|line| line.starts_with("=== ")).count(), 5);

    assert!(stdout.contains("=== frame 1/5 | tenant=demo channel=a seq=0 | visible 1-2 of 2 | anchor=3 | next=older"));
    assert!(stdout.contains("=== frame 2/5 | tenant=demo channel=a seq=0 | visible 3-4 of 4 | anchor=3 | next=-"));
    assert!(stdout.contains("=== frame 3/5 | tenant=demo channel=a seq=3 | visible 3-4 of 4 | anchor=3 | next=-"));
    assert!(stdout.contains("=== frame 4/5 | tenant=demo channel=b seq=0 | visible 1-2 of 2 | anchor=3 | next=older"));
    assert!(stdout.contains("=== frame 5/5 | tenant=demo channel=a seq=3 | visible 3-4 of 4 | anchor=3 | next=-"));

    // Frame 3 and 5 show the edit and replacement row, not the deleted row 4.
    assert!(stdout.contains("[3#2] Ada: a-3-edited\n[5#1] Ada: a-5\n"));
    assert!(!stdout.contains("[3#1] Ada: a-3\n[5#1]"));

    // Frame order: a, a, a, b, a.
    let headers: Vec<&str> = lines.iter().filter(|line| line.starts_with("=== ")).copied().collect();
    assert!(headers[2].contains("channel=a"));
    assert!(headers[3].contains("channel=b"));
    assert!(headers[4].contains("channel=a"));
}

#[test]
fn cli_accepts_equals_form_and_bounds_default_height() {
    let output = run(&["--height=3"], FIVE);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("visible 2-4 of 4 | anchor=3"));

    let rows: Vec<String> = (1..=12)
        .map(|id| format!(r#"{{"id":{id},"revision":1,"author":"Ada","text":"a-{id}"}}"#))
        .collect();
    let input = format!(
        r#"[{{"tenant":"demo","channel":"a","seq":0,"rows":[{}],"next":null}}]"#,
        rows.join(",")
    );
    let output = run(&[], &input);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    // Default height is 8: the newest eight rows, 5 through 12.
    assert!(stdout.contains("visible 5-12 of 12 | anchor=5"));
    assert!(stdout.contains("[5#1] Ada: a-5\n"));
    assert!(!stdout.contains("[4#1] Ada: a-4\n"));
}

#[test]
fn cli_output_escapes_hostile_text() {
    let input = r#"[{"tenant":"demo","channel":"a","seq":0,"rows":[
      {"id":1,"revision":1,"author":"Ada\u001b[31m","text":"hi\r\nthere\t\u001b[2J\u202e"}
    ],"next":null}]"#;
    let output = run(&["--height", "1"], input);
    assert!(output.status.success());
    assert!(output.stdout.iter().all(|&byte| byte != 0x1b && byte != 0x07 && byte != 0x08));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.chars().any(|c| c.is_control() && c != '\n'));
    assert!(stdout.contains(r"Ada\u{001b}[31m"));
    assert!(stdout.contains(r"hi\r\nthere\t\u{001b}[2J\u{202e}"));
}

#[test]
fn cli_rejects_bad_input_without_partial_output() {
    let cases = [
        (vec!["--height", "0"], FIVE),
        (vec!["--height", "abc"], FIVE),
        (vec!["--bogus"], FIVE),
        (vec![], "not json"),
        (vec![], r#"{"tenant":"demo"}"#),
        (
            vec![],
            r#"[{"tenant":"demo","channel":"a","seq":0,"rows":[],"next":null},
                {"tenant":"demo","channel":"a","seq":0,"rows":[{"id":0,"revision":1,"author":"Ada","text":"x"}],"next":null}]"#,
        ),
    ];
    for (args, stdin) in cases {
        let output = run(&args, stdin);
        assert!(!output.status.success(), "accepted args={args:?} stdin={stdin}");
        assert!(output.stdout.is_empty(), "partial stdout for args={args:?}");
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn cli_reports_help() {
    let output = run(&["--help"], "");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Usage: intent-pilot-view [--height N]"));
}
