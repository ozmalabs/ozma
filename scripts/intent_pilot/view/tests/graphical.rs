#![cfg(feature = "graphical")]

//! End-to-end X11 pager test against a private Xvfb display.
//! Skipped (empty) when built without `--features graphical`.

use serde_json::{json, Value};
use std::ffi::{c_char, c_int, c_long, c_uchar, c_uint, c_ulong, c_void, CStr, CString};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;
type KeySym = c_ulong;

const KEY_PRESS: c_int = 2;
const BUTTON_PRESS: c_int = 4;
const CLIENT_MESSAGE: c_int = 33;

#[derive(Clone, Copy)]
#[repr(C)]
struct XKeyEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    root: Window,
    subwindow: Window,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    keycode: c_uint,
    same_screen: c_int,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct XButtonEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    root: Window,
    subwindow: Window,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    button: c_uint,
    same_screen: c_int,
}

#[derive(Clone, Copy)]
#[repr(C)]
union ClientData {
    l: [c_long; 5],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct XClientMessageEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: ClientData,
}

#[repr(C)]
union XEvent {
    type_: c_int,
    xkey: XKeyEvent,
    xbutton: XButtonEvent,
    xclient: XClientMessageEvent,
    pad: [c_long; 24],
}

#[link(name = "X11")]
extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut Display;
    fn XCloseDisplay(display: *mut Display) -> c_int;
    fn XDefaultScreen(display: *mut Display) -> c_int;
    fn XRootWindow(display: *mut Display, screen: c_int) -> Window;
    fn XQueryTree(
        display: *mut Display,
        window: Window,
        root_return: *mut Window,
        parent_return: *mut Window,
        children_return: *mut *mut Window,
        nchildren_return: *mut c_uint,
    ) -> c_int;
    fn XFetchName(display: *mut Display, window: Window, name_return: *mut *mut c_char) -> c_int;
    fn XFree(data: *mut c_void) -> c_int;
    fn XInternAtom(display: *mut Display, name: *const c_char, only_if_exists: c_int) -> Atom;
    fn XStringToKeysym(name: *const c_char) -> KeySym;
    fn XKeysymToKeycode(display: *mut Display, keysym: KeySym) -> c_uchar;
    fn XSendEvent(
        display: *mut Display,
        window: Window,
        propagate: c_int,
        event_mask: c_long,
        event: *mut XEvent,
    ) -> c_int;
    fn XFlush(display: *mut Display) -> c_int;
    fn XSync(display: *mut Display, discard: c_int) -> c_int;
    fn XSetErrorHandler(handler: *mut c_void) -> *mut c_void;
}

unsafe extern "C" fn ignore_x_error(_display: *mut Display, _event: *mut c_void) -> c_int {
    0
}

struct XServer {
    child: Child,
    display: *mut Display,
    root: Window,
    number: u32,
}

impl XServer {
    fn start() -> Self {
        let base = 100 + (std::process::id() % 1000);
        for offset in 0..200 {
            let number = base + offset;
            if std::path::Path::new(&format!("/tmp/.X{number}-lock")).exists() {
                continue;
            }
            let mut child = match Command::new("Xvfb")
                .args([
                    &format!(":{number}"),
                    "-screen",
                    "0",
                    "1024x768x24",
                    "-nolisten",
                    "tcp",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child,
                Err(error) => panic!("unable to start Xvfb: {error}"),
            };
            let name = CString::new(format!(":{number}")).unwrap();
            let mut display = ptr::null_mut();
            for _ in 0..100 {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                let candidate = unsafe { XOpenDisplay(name.as_ptr()) };
                if !candidate.is_null() {
                    display = candidate;
                    break;
                }
                thread::sleep(Duration::from_millis(30));
            }
            if display.is_null() {
                let _ = child.kill();
                let _ = child.wait();
                continue;
            }
            unsafe {
                XSetErrorHandler(ignore_x_error as *const () as *mut c_void);
            }
            let screen = unsafe { XDefaultScreen(display) };
            let root = unsafe { XRootWindow(display, screen) };
            return Self {
                child,
                display,
                root,
                number,
            };
        }
        panic!("could not start Xvfb on any display");
    }

    fn name(&self) -> String {
        format!(":{}", self.number)
    }
}

impl Drop for XServer {
    fn drop(&mut self) {
        unsafe {
            XCloseDisplay(self.display);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct PagerSession {
    child: Child,
    lines: Receiver<String>,
}

impl PagerSession {
    fn start(server: &XServer, args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pager"))
            .arg("--graphical")
            .args(args)
            .env("DISPLAY", server.name())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn graphical pager");
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child, lines }
    }

    fn next_line(&self) -> String {
        self.lines
            .recv_timeout(Duration::from_secs(5))
            .expect("timed out waiting for pager JSON state line")
    }

    fn expect_state(
        &self,
        page: i64,
        total: i64,
        prev_disabled: bool,
        next_disabled: bool,
        callback: Option<i64>,
    ) {
        let line = self.next_line();
        let value: Value = serde_json::from_str(&line).expect("pager state line is JSON");
        assert_eq!(
            value,
            json!({
                "page": page,
                "total": total,
                "status": format!("Page {page} of {total}"),
                "prev_disabled": prev_disabled,
                "next_disabled": next_disabled,
                "callback": callback,
                "mode": "native",
            }),
            "unexpected state line: {line}"
        );
    }

    fn expect_line(&self, expected: &str) {
        assert_eq!(self.next_line(), expected);
    }

    fn expect_no_line(&self, duration: Duration) {
        match self.lines.recv_timeout(duration) {
            Ok(line) => panic!("unexpected extra pager state line: {line}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("pager stdout closed early"),
        }
    }

    fn expect_no_more_lines(&self) {
        let deadline = Instant::now() + Duration::from_millis(100);
        loop {
            match self.lines.recv_timeout(Duration::from_millis(10)) {
                Ok(line) => panic!("unexpected extra pager state line: {line}"),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        return;
                    }
                }
            }
        }
    }

    fn wait_success(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.child.try_wait().expect("wait for pager") {
                Some(status) => {
                    assert!(status.success(), "pager exited with {status}");
                    return;
                }
                None if Instant::now() >= deadline => {
                    let _ = self.child.kill();
                    panic!("pager did not exit after close/disable");
                }
                None => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

impl Drop for PagerSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_window(display: *mut Display, root: Window, title: &str) -> Window {
    for _ in 0..150 {
        let mut root_return = 0;
        let mut parent_return = 0;
        let mut children: *mut Window = ptr::null_mut();
        let mut count: c_uint = 0;
        let ok = unsafe {
            XQueryTree(
                display,
                root,
                &mut root_return,
                &mut parent_return,
                &mut children,
                &mut count,
            )
        };
        if ok != 0 && !children.is_null() {
            for index in 0..count as usize {
                let window = unsafe { *children.add(index) };
                let mut name: *mut c_char = ptr::null_mut();
                if unsafe { XFetchName(display, window, &mut name) } != 0 && !name.is_null() {
                    let matched = unsafe { CStr::from_ptr(name) }
                        .to_str()
                        .map(|value| value == title)
                        .unwrap_or(false);
                    unsafe {
                        XFree(name as *mut c_void);
                    }
                    if matched {
                        unsafe {
                            XFree(children as *mut c_void);
                        }
                        return window;
                    }
                }
            }
            unsafe {
                XFree(children as *mut c_void);
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("pager window {title:?} did not appear");
}

fn key_code(display: *mut Display, name: &str) -> c_uint {
    let name = CString::new(name).unwrap();
    unsafe {
        let keysym = XStringToKeysym(name.as_ptr());
        assert_ne!(keysym, 0, "unknown keysym {name:?}");
        XKeysymToKeycode(display, keysym) as c_uint
    }
}

fn send_key(display: *mut Display, window: Window, root: Window, name: &str) {
    let mut event: XEvent = unsafe { std::mem::zeroed() };
    event.xkey = XKeyEvent {
        type_: KEY_PRESS,
        serial: 0,
        send_event: 0,
        display,
        window,
        root,
        subwindow: 0,
        time: 0,
        x: 1,
        y: 1,
        x_root: 1,
        y_root: 1,
        state: 0,
        keycode: key_code(display, name),
        same_screen: 1,
    };
    unsafe {
        assert_ne!(XSendEvent(display, window, 0, 0, &mut event), 0);
        XFlush(display);
    }
}

fn send_click(display: *mut Display, window: Window, root: Window, x: i32, y: i32) {
    let mut event: XEvent = unsafe { std::mem::zeroed() };
    event.xbutton = XButtonEvent {
        type_: BUTTON_PRESS,
        serial: 0,
        send_event: 0,
        display,
        window,
        root,
        subwindow: 0,
        time: 0,
        x,
        y,
        x_root: x,
        y_root: y,
        state: 0,
        button: 1,
        same_screen: 1,
    };
    unsafe {
        assert_ne!(XSendEvent(display, window, 0, 0, &mut event), 0);
        XFlush(display);
    }
}

fn send_wm_delete(display: *mut Display, window: Window) {
    let protocols_name = CString::new("WM_PROTOCOLS").unwrap();
    let delete_name = CString::new("WM_DELETE_WINDOW").unwrap();
    let (protocols, delete) = unsafe {
        (
            XInternAtom(display, protocols_name.as_ptr(), 0),
            XInternAtom(display, delete_name.as_ptr(), 0),
        )
    };
    let mut event: XEvent = unsafe { std::mem::zeroed() };
    event.xclient = XClientMessageEvent {
        type_: CLIENT_MESSAGE,
        serial: 0,
        send_event: 0,
        display,
        window,
        message_type: protocols,
        format: 32,
        data: ClientData {
            l: [delete as c_long, 0, 0, 0, 0],
        },
    };
    unsafe {
        assert_ne!(XSendEvent(display, window, 0, 0, &mut event), 0);
        XFlush(display);
    }
}

#[test]
fn graphical_keyboard_mouse_disable_and_close() {
    let server = XServer::start();
    let display = server.display;
    let root = server.root;

    // Keyboard navigation, mouse buttons, boundary suppression, disable.
    let mut session = PagerSession::start(&server, &["--page", "2", "--total", "5"]);
    let window = find_window(display, root, "Ozma Pager");
    unsafe {
        XSync(display, 0);
    }
    session.expect_state(2, 5, false, false, None);

    // Keyboard: n -> next, Right -> next.
    send_key(display, window, root, "n");
    session.expect_state(3, 5, false, false, Some(3));
    send_key(display, window, root, "Right");
    session.expect_state(4, 5, false, false, Some(4));
    send_key(display, window, root, "p");
    session.expect_state(3, 5, false, false, Some(3));
    send_key(display, window, root, "Left");
    session.expect_state(2, 5, false, false, Some(2));

    // Mouse buttons: layout constants from graphical.rs
    // Previous x=24..124, Next x=134..234, Disable x=244..344, y=166..208.
    send_click(display, window, root, 180, 187); // Next -> page 3
    session.expect_state(3, 5, false, false, Some(3));
    send_click(display, window, root, 74, 187); // Previous -> page 2
    session.expect_state(2, 5, false, false, Some(2));
    send_click(display, window, root, 180, 187); // Next -> page 3
    session.expect_state(3, 5, false, false, Some(3));
    send_click(display, window, root, 180, 187); // Next -> page 4
    session.expect_state(4, 5, false, false, Some(4));
    send_click(display, window, root, 180, 187); // Next -> page 5
    session.expect_state(5, 5, false, true, Some(5));

    // At the last page Next is disabled: no state line and no callback.
    send_key(display, window, root, "n");
    send_click(display, window, root, 180, 187);
    session.expect_no_line(Duration::from_millis(150));
    send_key(display, window, root, "Left");
    session.expect_state(4, 5, false, false, Some(4));

    // Disable switches to engine mode, prints one engine state line, and exits.
    send_click(display, window, root, 294, 187); // Disable button
    session.expect_line(r#"{"mode":"engine"}"#);
    session.wait_success();

    // Close via q, Escape, and WM_DELETE_WINDOW without extra state lines.
    for close in ["q", "Escape", "wm_delete"] {
        let mut session = PagerSession::start(&server, &["--total", "3", "--page", "1"]);
        let window = find_window(display, root, "Ozma Pager");
        session.expect_state(1, 3, true, false, None);
        if close == "wm_delete" {
            send_wm_delete(display, window);
        } else {
            send_key(display, window, root, close);
        }
        session.wait_success();
        session.expect_no_more_lines();
    }

    // Close button exits cleanly too.
    let mut session = PagerSession::start(&server, &["--total", "3", "--page", "2"]);
    let window = find_window(display, root, "Ozma Pager");
    session.expect_state(2, 3, false, false, None);
    send_click(display, window, root, 405, 187); // Close button
    session.wait_success();
    session.expect_no_more_lines();
}

#[test]
fn graphical_without_display_fails_cleanly() {
    let output = Command::new(env!("CARGO_BIN_EXE_pager"))
        .args(["--graphical", "--total", "5", "--page", "2"])
        .env_remove("DISPLAY")
        .stdin(Stdio::null())
        .output()
        .expect("run graphical pager without DISPLAY");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}
