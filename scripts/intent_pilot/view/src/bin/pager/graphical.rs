//! Native X11 graphical pager view (feature `graphical`).
//!
//! Uses only system libX11 through C FFI so the default build stays
//! dependency-free. All pager state transitions go through the same `Pager`
//! type as the LINE protocol and terminal view; every changed state is printed
//! as one flushed JSON line on stdout.

#![allow(dead_code)]

use super::{write_line, Pager, Response};
use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_ushort, c_void, CString};
use std::io;
use std::mem::MaybeUninit;
use std::process::ExitCode;
use std::ptr;

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;
type Colormap = c_ulong;
type Gc = *mut c_void;
type KeySym = c_ulong;
type Bool = c_int;
type Status = c_int;

const KEY_PRESS: c_int = 2;
const BUTTON_PRESS: c_int = 4;
const EXPOSE: c_int = 12;
const CLIENT_MESSAGE: c_int = 33;

const KEY_PRESS_MASK: c_long = 1 << 0;
const BUTTON_PRESS_MASK: c_long = 1 << 2;
const EXPOSURE_MASK: c_long = 1 << 15;

const BUTTON1: c_uint = 1;
const BUTTON4: c_uint = 4;
const BUTTON5: c_uint = 5;

const XK_ESCAPE: KeySym = 0xff1b;
const XK_RETURN: KeySym = 0xff0d;
const XK_LEFT: KeySym = 0xff51;
const XK_RIGHT: KeySym = 0xff53;

const WIDTH: u32 = 480;
const HEIGHT: u32 = 300;
const BTN_Y: i32 = 166;
const BTN_H: u32 = 42;
const CHAR_W: i32 = 6;

#[derive(Clone, Copy)]
#[repr(C)]
struct XAnyEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: Bool,
    display: *mut Display,
    window: Window,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct XKeyEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: Bool,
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
    same_screen: Bool,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct XButtonEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: Bool,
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
    same_screen: Bool,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct XExposeEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: Bool,
    display: *mut Display,
    window: Window,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    count: c_int,
}

#[derive(Clone, Copy)]
#[repr(C)]
union ClientData {
    b: [c_char; 20],
    s: [i16; 10],
    l: [c_long; 5],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct XClientMessageEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: Bool,
    display: *mut Display,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: ClientData,
}

#[repr(C)]
union XEvent {
    type_: c_int,
    xany: XAnyEvent,
    xkey: XKeyEvent,
    xbutton: XButtonEvent,
    xexpose: XExposeEvent,
    xclient: XClientMessageEvent,
    pad: [c_long; 24],
}

#[repr(C)]
struct XColor {
    pixel: c_ulong,
    red: c_ushort,
    green: c_ushort,
    blue: c_ushort,
    flags: c_char,
    pad: c_char,
}

#[link(name = "X11")]
extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut Display;
    fn XCloseDisplay(display: *mut Display) -> c_int;
    fn XDefaultScreen(display: *mut Display) -> c_int;
    fn XRootWindow(display: *mut Display, screen: c_int) -> Window;
    fn XDefaultColormap(display: *mut Display, screen: c_int) -> Colormap;
    fn XBlackPixel(display: *mut Display, screen: c_int) -> c_ulong;
    fn XWhitePixel(display: *mut Display, screen: c_int) -> c_ulong;
    fn XAllocNamedColor(
        display: *mut Display,
        colormap: Colormap,
        name: *const c_char,
        screen_def: *mut XColor,
        exact_def: *mut XColor,
    ) -> Status;
    fn XCreateSimpleWindow(
        display: *mut Display,
        parent: Window,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
        border_width: c_uint,
        border: c_ulong,
        background: c_ulong,
    ) -> Window;
    fn XDestroyWindow(display: *mut Display, window: Window) -> c_int;
    fn XSelectInput(display: *mut Display, window: Window, mask: c_long) -> c_int;
    fn XMapWindow(display: *mut Display, window: Window) -> c_int;
    fn XSetInputFocus(display: *mut Display, window: Window, revert_to: c_int, time: c_ulong)
        -> c_int;
    fn XStoreName(display: *mut Display, window: Window, name: *const c_char) -> c_int;
    fn XInternAtom(display: *mut Display, name: *const c_char, only_if_exists: Bool) -> Atom;
    fn XSetWMProtocols(
        display: *mut Display,
        window: Window,
        protocols: *mut Atom,
        count: c_int,
    ) -> Status;
    fn XSetErrorHandler(handler: *mut c_void) -> *mut c_void;
    fn XNextEvent(display: *mut Display, event: *mut XEvent) -> c_int;
    fn XLookupKeysym(key: *mut XKeyEvent, index: c_int) -> KeySym;
    fn XCreateGC(
        display: *mut Display,
        drawable: Window,
        value_mask: c_ulong,
        values: *mut c_void,
    ) -> Gc;
    fn XFreeGC(display: *mut Display, gc: Gc) -> c_int;
    fn XSetForeground(display: *mut Display, gc: Gc, foreground: c_ulong) -> c_int;
    fn XFillRectangle(
        display: *mut Display,
        drawable: Window,
        gc: Gc,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
    ) -> c_int;
    fn XDrawRectangle(
        display: *mut Display,
        drawable: Window,
        gc: Gc,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
    ) -> c_int;
    fn XDrawString(
        display: *mut Display,
        drawable: Window,
        gc: Gc,
        x: c_int,
        y: c_int,
        text: *const c_char,
        length: c_int,
    ) -> c_int;
    fn XDrawLine(
        display: *mut Display,
        drawable: Window,
        gc: Gc,
        x1: c_int,
        y1: c_int,
        x2: c_int,
        y2: c_int,
    ) -> c_int;
    fn XFlush(display: *mut Display) -> c_int;
    fn XSync(display: *mut Display, discard: Bool) -> c_int;
}

unsafe extern "C" fn ignore_x_error(_display: *mut Display, _event: *mut c_void) -> c_int {
    0
}

struct Colors {
    background: c_ulong,
    text: c_ulong,
    muted: c_ulong,
    accent: c_ulong,
    button: c_ulong,
    button_border: c_ulong,
    disabled_button: c_ulong,
    disabled_border: c_ulong,
    disabled_text: c_ulong,
    engine_background: c_ulong,
    engine_text: c_ulong,
    engine_accent: c_ulong,
}

unsafe fn alloc_color(
    display: *mut Display,
    screen: c_int,
    name: &str,
    fallback: c_ulong,
) -> c_ulong {
    let colormap = XDefaultColormap(display, screen);
    let c_name = match CString::new(name) {
        Ok(value) => value,
        Err(_) => return fallback,
    };
    let mut screen_def = XColor {
        pixel: 0,
        red: 0,
        green: 0,
        blue: 0,
        flags: 0,
        pad: 0,
    };
    let mut exact_def = XColor {
        pixel: 0,
        red: 0,
        green: 0,
        blue: 0,
        flags: 0,
        pad: 0,
    };
    if XAllocNamedColor(
        display,
        colormap,
        c_name.as_ptr(),
        &mut screen_def,
        &mut exact_def,
    ) != 0
    {
        screen_def.pixel
    } else {
        fallback
    }
}

impl Colors {
    unsafe fn load(display: *mut Display, screen: c_int) -> Self {
        let black = XBlackPixel(display, screen);
        let white = XWhitePixel(display, screen);
        Self {
            background: alloc_color(display, screen, "#f8fafc", white),
            text: alloc_color(display, screen, "#0f172a", black),
            muted: alloc_color(display, screen, "#475569", black),
            accent: alloc_color(display, screen, "#2563eb", black),
            button: alloc_color(display, screen, "#e2e8f0", white),
            button_border: alloc_color(display, screen, "#334155", black),
            disabled_button: alloc_color(display, screen, "#f1f5f9", white),
            disabled_border: alloc_color(display, screen, "#cbd5e1", black),
            disabled_text: alloc_color(display, screen, "#94a3b8", black),
            engine_background: alloc_color(display, screen, "#111827", black),
            engine_text: alloc_color(display, screen, "#f9fafb", white),
            engine_accent: alloc_color(display, screen, "#f59e0b", white),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Next,
    Prev,
    Disable,
    Close,
}

#[derive(Clone, Copy)]
struct ButtonLayout {
    action: Action,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    label: &'static str,
}

const BUTTONS: [ButtonLayout; 4] = [
    ButtonLayout {
        action: Action::Prev,
        x: 24,
        y: BTN_Y,
        w: 100,
        h: BTN_H,
        label: "Previous",
    },
    ButtonLayout {
        action: Action::Next,
        x: 134,
        y: BTN_Y,
        w: 100,
        h: BTN_H,
        label: "Next",
    },
    ButtonLayout {
        action: Action::Disable,
        x: 244,
        y: BTN_Y,
        w: 100,
        h: BTN_H,
        label: "Disable",
    },
    ButtonLayout {
        action: Action::Close,
        x: 354,
        y: BTN_Y,
        w: 102,
        h: BTN_H,
        label: "Close",
    },
];

fn hit_test(x: i32, y: i32) -> Option<Action> {
    BUTTONS.iter().find_map(|button| {
        if x >= button.x
            && x < button.x + button.w as i32
            && y >= button.y
            && y < button.y + button.h as i32
        {
            Some(button.action)
        } else {
            None
        }
    })
}

fn key_action(keysym: KeySym) -> Option<Action> {
    match keysym {
        XK_ESCAPE => Some(Action::Close),
        XK_RETURN | XK_RIGHT => Some(Action::Next),
        XK_LEFT => Some(Action::Prev),
        _ => match keysym {
            0x20 => Some(Action::Next), // space
            0x71 | 0x51 => Some(Action::Close), // q/Q
            0x6e | 0x4e | 0x6a | 0x4a | 0x6c | 0x4c => Some(Action::Next), // n/N/j/J/l/L
            0x70 | 0x50 | 0x6b | 0x4b | 0x68 | 0x48 => Some(Action::Prev), // p/P/k/K/h/H
            0x64 | 0x44 => Some(Action::Disable), // d/D
            _ => None,
        },
    }
}

struct Painter {
    display: *mut Display,
    window: Window,
    gc: Gc,
    colors: Colors,
}

impl Painter {
    unsafe fn fill(&self, color: c_ulong, x: i32, y: i32, w: u32, h: u32) {
        XSetForeground(self.display, self.gc, color);
        XFillRectangle(self.display, self.window, self.gc, x, y, w, h);
    }

    unsafe fn outline(&self, color: c_ulong, x: i32, y: i32, w: u32, h: u32) {
        XSetForeground(self.display, self.gc, color);
        XDrawRectangle(
            self.display,
            self.window,
            self.gc,
            x,
            y,
            w.saturating_sub(1),
            h.saturating_sub(1),
        );
    }

    unsafe fn text(&self, color: c_ulong, x: i32, y: i32, text: &str) {
        XSetForeground(self.display, self.gc, color);
        XDrawString(
            self.display,
            self.window,
            self.gc,
            x,
            y,
            text.as_ptr() as *const c_char,
            text.len() as c_int,
        );
    }

    unsafe fn line(&self, color: c_ulong, x1: i32, y1: i32, x2: i32, y2: i32) {
        XSetForeground(self.display, self.gc, color);
        XDrawLine(self.display, self.window, self.gc, x1, y1, x2, y2);
    }

    unsafe fn clear(&self, background: c_ulong) {
        self.fill(background, 0, 0, WIDTH, HEIGHT);
    }

    unsafe fn paint_native(&self, pager: &Pager) {
        self.clear(self.colors.background);
        self.fill(self.colors.accent, 0, 0, WIDTH, 6);
        self.text(self.colors.text, 24, 44, "Ozma Pager");
        self.text(self.colors.muted, 24, 62, "Native graphical pager");

        let status = pager.status();
        self.text(self.colors.text, 24, 94, &status);
        self.text(
            self.colors.muted,
            24,
            120,
            &format!(
                "Previous: {}",
                if pager.prev_disabled() {
                    "disabled"
                } else {
                    "enabled"
                }
            ),
        );
        self.text(
            self.colors.muted,
            24,
            140,
            &format!(
                "Next: {}",
                if pager.next_disabled() {
                    "disabled"
                } else {
                    "enabled"
                }
            ),
        );

        for button in BUTTONS {
            let disabled = match button.action {
                Action::Prev => pager.prev_disabled(),
                Action::Next => pager.next_disabled(),
                Action::Disable | Action::Close => false,
            };
            let (fill, border, label) = if disabled {
                (
                    self.colors.disabled_button,
                    self.colors.disabled_border,
                    self.colors.disabled_text,
                )
            } else {
                (
                    self.colors.button,
                    self.colors.button_border,
                    self.colors.text,
                )
            };
            self.fill(fill, button.x, button.y, button.w, button.h);
            self.outline(border, button.x, button.y, button.w, button.h);
            let text_w = button.label.len() as i32 * CHAR_W;
            let text_x = button.x + (button.w as i32 - text_w) / 2;
            let text_y = button.y + (button.h as i32 + 9) / 2;
            self.text(label, text_x, text_y, button.label);
            if !disabled {
                self.line(
                    self.colors.accent,
                    button.x + 8,
                    button.y + button.h as i32 - 5,
                    button.x + button.w as i32 - 8,
                    button.y + button.h as i32 - 5,
                );
            }
        }

        self.text(self.colors.accent, 24, 246, "[mode: native]");
        self.text(
            self.colors.muted,
            24,
            274,
            "n/right/space next   p/left prev   d disable   q close",
        );
    }

    unsafe fn paint_engine(&self) {
        self.clear(self.colors.engine_background);
        self.fill(self.colors.engine_accent, 0, 0, WIDTH, 6);
        self.text(self.colors.engine_text, 24, 52, "Ozma Pager");
        self.text(self.colors.engine_accent, 24, 124, "[mode: engine]");
        self.text(
            self.colors.engine_text,
            24,
            152,
            "Native pager disabled; input falls back to engine.",
        );
    }
}

pub(super) fn run(pager: Pager) -> Result<ExitCode, String> {
    unsafe { run_x11(pager) }
}

unsafe fn run_x11(mut pager: Pager) -> Result<ExitCode, String> {
    let display = XOpenDisplay(ptr::null());
    if display.is_null() {
        return Err(
            "unable to open X11 display (set DISPLAY, or use --terminal without graphics)".into(),
        );
    }

    XSetErrorHandler(ignore_x_error as *const () as *mut c_void);
    let screen = XDefaultScreen(display);
    let root = XRootWindow(display, screen);
    let colors = Colors::load(display, screen);

    let window = XCreateSimpleWindow(
        display,
        root,
        80,
        80,
        WIDTH,
        HEIGHT,
        1,
        colors.button_border,
        colors.background,
    );
    if window == 0 {
        XCloseDisplay(display);
        return Err("unable to create X11 window".into());
    }

    let title = CString::new("Ozma Pager").expect("title has no NUL");
    XStoreName(display, window, title.as_ptr());
    let wm_delete_name = CString::new("WM_DELETE_WINDOW").expect("atom has no NUL");
    let wm_delete = XInternAtom(display, wm_delete_name.as_ptr(), 0);
    let mut protocols = [wm_delete];
    XSetWMProtocols(display, window, protocols.as_mut_ptr(), 1);
    XSelectInput(
        display,
        window,
        KEY_PRESS_MASK | BUTTON_PRESS_MASK | EXPOSURE_MASK,
    );
    XMapWindow(display, window);
    XSync(display, 0);
    // Best effort in bare X servers without a window manager; a real WM may
    // assign focus itself and a rejected request is ignored by our handler.
    XSetInputFocus(display, window, 2, 0);
    XFlush(display);

    let gc = XCreateGC(display, window, 0, ptr::null_mut());
    let painter = Painter {
        display,
        window,
        gc,
        colors,
    };
    painter.paint_native(&pager);
    XFlush(display);

    let mut out = io::stdout().lock();
    if write_line(&mut out, &pager.response(None)).is_err() {
        XFreeGC(display, gc);
        XDestroyWindow(display, window);
        XCloseDisplay(display);
        return Ok(ExitCode::SUCCESS);
    }

    loop {
        let mut raw = MaybeUninit::<XEvent>::uninit();
        if XNextEvent(display, raw.as_mut_ptr()) != 0 {
            break;
        }
        let event = raw.assume_init();
        let kind = event.type_;
        let action = match kind {
            KEY_PRESS => {
                let mut key = event.xkey;
                let sym = XLookupKeysym(&mut key, 0);
                key_action(sym)
            }
            BUTTON_PRESS => {
                let button = event.xbutton;
                if button.button == BUTTON1 {
                    hit_test(button.x, button.y)
                } else if button.button == BUTTON4 {
                    Some(Action::Prev)
                } else if button.button == BUTTON5 {
                    Some(Action::Next)
                } else {
                    None
                }
            }
            CLIENT_MESSAGE => {
                let client = event.xclient;
                let protocol = client.data.l[0] as Atom;
                if client.format == 32 && protocol == wm_delete {
                    Some(Action::Close)
                } else {
                    None
                }
            }
            EXPOSE => {
                painter.paint_native(&pager);
                XFlush(display);
                None
            }
            _ => None,
        };

        let Some(action) = action else {
            continue;
        };
        match action {
            Action::Close => break,
            Action::Disable => {
                painter.paint_engine();
                XFlush(display);
                let _ = write_line(&mut out, &Response::Engine);
                break;
            }
            Action::Next | Action::Prev => {
                let before = (pager.page, pager.total);
                let response = if action == Action::Next {
                    pager.next()
                } else {
                    pager.prev()
                };
                let changed = (pager.page, pager.total) != before;
                if changed && write_line(&mut out, &response).is_err() {
                    break;
                }
                painter.paint_native(&pager);
                XFlush(display);
            }
        }
    }

    XFreeGC(display, gc);
    XDestroyWindow(display, window);
    XCloseDisplay(display);
    Ok(ExitCode::SUCCESS)
}
