use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_pager")
}

#[test]
fn oversized_command_cannot_be_split_into_two_actions() {
    let mut session = Session::spawn(&[]);
    let payload = format!("{}{{\"action\":\"next\"}}", " ".repeat(4097));
    assert_eq!(session.send_raw(&payload), r#"{"mode":"engine"}"#);
    let result = session.finish();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Session {
    fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(binary())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pager");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send_raw(&mut self, line: &str) -> String {
        writeln!(self.stdin, "{line}").expect("write command");
        self.stdin.flush().expect("flush command");
        self.read_line()
    }

    fn send(&mut self, command: Value) -> Value {
        let line = self.send_raw(&command.to_string());
        serde_json::from_str(&line).expect("response is JSON")
    }

    fn read_line(&mut self) -> String {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).expect("read response");
        assert!(read > 0, "pager closed stdout unexpectedly");
        assert!(line.ends_with('\n'), "response must be one line");
        line.trim_end_matches(['\r', '\n']).to_string()
    }

    fn finish(self) -> std::process::Output {
        drop(self.stdin);
        self.child.wait_with_output().expect("wait for pager")
    }
}

fn assert_native(
    response: &Value,
    page: i64,
    total: i64,
    prev_disabled: bool,
    next_disabled: bool,
    callback: Option<i64>,
) {
    assert_eq!(
        response,
        &json!({
            "page": page,
            "total": total,
            "status": format!("Page {page} of {total}"),
            "prev_disabled": prev_disabled,
            "next_disabled": next_disabled,
            "callback": callback,
            "mode": "native",
        }),
        "unexpected response: {response}"
    );
}

fn assert_engine(response: &Value) {
    assert_eq!(response, &json!({"mode": "engine"}));
}

#[test]
fn live_stdin_transitions_and_boundaries() {
    let mut session = Session::spawn(&[]);

    assert_native(
        &session.send(json!({"action":"render","page":1,"total":3})),
        1,
        3,
        true,
        false,
        None,
    );
    assert_native(
        &session.send(json!({"action":"next"})),
        2,
        3,
        false,
        false,
        Some(2),
    );
    assert_native(
        &session.send(json!({"action":"next"})),
        3,
        3,
        false,
        true,
        Some(3),
    );
    // At the last page next is disabled and no callback fires.
    assert_native(
        &session.send(json!({"action":"next"})),
        3,
        3,
        false,
        true,
        None,
    );
    assert_native(
        &session.send(json!({"action":"prev"})),
        2,
        3,
        false,
        false,
        Some(2),
    );
    assert_native(
        &session.send(json!({"action":"prev"})),
        1,
        3,
        true,
        false,
        Some(1),
    );
    // At the first page prev is disabled and no callback fires.
    assert_native(
        &session.send(json!({"action":"prev"})),
        1,
        3,
        true,
        false,
        None,
    );
    // render never fires a callback, even when it moves page.
    assert_native(
        &session.send(json!({"action":"render","page":9,"total":4})),
        4,
        4,
        false,
        true,
        None,
    );
    assert_native(
        &session.send(json!({"action":"render","page":0,"total":4})),
        1,
        4,
        true,
        false,
        None,
    );
    assert_native(
        &session.send(json!({"action":"render","page":2,"total":1})),
        1,
        1,
        true,
        true,
        None,
    );
    assert_native(
        &session.send(json!({"action":"next"})),
        1,
        1,
        true,
        true,
        None,
    );

    let output = session.finish();
    assert!(output.status.success());
}

#[test]
fn normalization_matches_pager_domain_bounds() {
    let mut session = Session::spawn(&[]);
    // Component uses Math.floor and clamps total to at least 1.
    assert_native(
        &session.send(json!({"action":"render","page":2.9,"total":3.9})),
        2,
        3,
        false,
        false,
        None,
    );
    assert_native(
        &session.send(json!({"action":"render","page":-5,"total":0})),
        1,
        1,
        true,
        true,
        None,
    );
    assert_native(
        &session.send(json!({"action":"render","page":3,"total":-2})),
        1,
        1,
        true,
        true,
        None,
    );
    assert_native(
        &session.send(json!({"action":"render","page":1e300,"total":2})),
        2,
        2,
        false,
        true,
        None,
    );
    let output = session.finish();
    assert!(output.status.success());
}

#[test]
fn raw_line_has_expected_fields_and_order() {
    let mut session = Session::spawn(&[]);
    let line = session.send_raw(r#"{"action":"render","page":1,"total":3}"#);
    assert_eq!(
        line,
        r#"{"page":1,"total":3,"status":"Page 1 of 3","prev_disabled":true,"next_disabled":false,"callback":null,"mode":"native"}"#
    );
    let line = session.send_raw(r#"{"action":"next"}"#);
    assert_eq!(
        line,
        r#"{"page":2,"total":3,"status":"Page 2 of 3","prev_disabled":false,"next_disabled":false,"callback":2,"mode":"native"}"#
    );
    let output = session.finish();
    assert!(output.status.success());
}

#[test]
fn disable_is_sticky_and_does_not_replay() {
    let mut session = Session::spawn(&[]);
    assert_native(
        &session.send(json!({"action":"render","page":1,"total":3})),
        1,
        3,
        true,
        false,
        None,
    );
    assert_native(
        &session.send(json!({"action":"next"})),
        2,
        3,
        false,
        false,
        Some(2),
    );

    assert_engine(&session.send(json!({"action":"disable"})));
    assert_engine(&session.send(json!({"action":"next"})));
    assert_engine(&session.send(json!({"action":"prev"})));
    assert_engine(&session.send(json!({"action":"render","page":1,"total":3})));
    assert_engine(&session.send(json!({"action":"disable"})));
    // Sticky engine mode still emits one fallback line per input line.
    assert_engine(&session.send_raw_not_json());
    let output = session.finish();
    assert!(output.status.success());
}

impl Session {
    fn send_raw_not_json(&mut self) -> Value {
        let line = self.send_raw("not json");
        serde_json::from_str(&line).expect("fallback response is JSON")
    }
}

#[test]
fn malformed_commands_fall_back_to_engine_without_replay() {
    let malformed = [
        "",
        "   ",
        "not json",
        "[]",
        "null",
        "{}",
        r#"{"action":1}"#,
        r#"{"action":"bogus"}"#,
        r#"{"action":"render"}"#,
        r#"{"action":"render","page":1}"#,
        r#"{"action":"render","total":3}"#,
        r#"{"action":"render","page":"1","total":3}"#,
        r#"{"action":"render","page":1,"total":null}"#,
        r#"{"action":"render","page":true,"total":3}"#,
        r#"{"action":"render","page":1,"total":3,"extra":1}"#,
        r#"{"action":"next","extra":1}"#,
        r#"{"action":"prev","page":1}"#,
        r#"{"action":"disable","extra":true}"#,
        r#"{"action":"render","page":1,"total":1e300}"#,
    ];

    for bad in malformed {
        let mut session = Session::spawn(&[]);
        assert_native(
            &session.send(json!({"action":"render","page":1,"total":2})),
            1,
            2,
            true,
            false,
            None,
        );
        let line = session.send_raw(bad);
        assert_eq!(
            line, r#"{"mode":"engine"}"#,
            "malformed command {bad:?} should fall back"
        );
        // Once in engine mode, later valid commands are not replayed.
        let line = session.send_raw(r#"{"action":"next"}"#);
        assert_eq!(line, r#"{"mode":"engine"}"#);
        let output = session.finish();
        assert!(
            output.status.success(),
            "fallback should still exit cleanly for {bad:?}"
        );
    }
}

#[test]
fn empty_input_produces_no_output() {
    let mut child = Command::new(binary())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pager");
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    assert!(stdout.is_empty());
}

#[test]
fn terminal_keyboard_view_navigates_and_falls_back() {
    let mut child = Command::new(binary())
        .args(["--terminal", "--page", "1", "--total", "3"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn terminal pager");
    let mut stdin = child.stdin.take().unwrap();
    // Start at page 1 of 3, move next twice, prev once, then quit.
    stdin.write_all(b"n\x1b[Cp q").unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Page 1 of 3"));
    assert!(stdout.contains("Page 2 of 3"));
    assert!(stdout.contains("Page 3 of 3"));
    assert!(stdout.contains("Previous: disabled"));
    assert!(stdout.contains("Next: disabled"));
    assert!(stdout.contains("mode: native"));

    let mut child = Command::new(binary())
        .args(["--terminal", "1", "2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn terminal pager");
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"nd").unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Page 2 of 2"));
    assert!(stdout.contains("mode: engine"));
}

#[test]
fn help_and_bad_args() {
    let output = Command::new(binary())
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("--terminal"));
    assert!(stdout.contains("\"action\":\"render\""));

    for args in [
        vec!["--bogus"],
        vec!["--page", "1"],
        vec!["--terminal", "--total", "abc"],
        vec!["--terminal", "--page", "1", "--page", "2"],
    ] {
        let output = Command::new(binary())
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success(), "accepted {args:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}
