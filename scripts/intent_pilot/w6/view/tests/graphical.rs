mod support;

use std::path::PathBuf;
use std::process::Command;

use support::{binary, Xvfb};

fn run_atspi(mode: &str) {
    // dbus-run-session provides a private accessibility bus; Xvfb provides a
    // private display. The Python script serves the unmodified W6 fixture.
    if Command::new("dbus-run-session")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipping AT-SPI check: dbus-run-session is not available");
        return;
    }
    let display = Xvfb::start();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/atspi_check.py");
    let output = Command::new("dbus-run-session")
        .args(["--", "python3"])
        .arg(&script)
        .arg(binary())
        .arg(mode)
        .env("DISPLAY", display.name())
        .output()
        .expect("run AT-SPI check under dbus-run-session");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "AT-SPI {mode} check failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("\"atspi\": true") && stdout.contains("\"keyboard\": true"),
        "AT-SPI {mode} check did not report success:\n{stdout}\n{stderr}"
    );
}

#[test]
fn atspi_accessibility_focus_selection_and_keyboard_native() {
    run_atspi("native");
}

#[test]
fn atspi_accessibility_focus_selection_and_keyboard_package() {
    run_atspi("package");
}
