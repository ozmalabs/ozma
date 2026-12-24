//! Interactive W6 channel view binary (`w6-view`).
//!
//! Launch: `w6-view --mode native|package --port N`
//!
//! The window is a real GTK 3 native window. stdin carries newline-delimited
//! JSON actions and stdout carries exactly one flushed JSON reply per action
//! line, written after the GTK widgets and focus have been updated. There is
//! no startup read and no stdout greeting.

mod gtk;

use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use intent_pilot::Mode;
use serde_json::Value;
use w6_view::{
    fetch_request, parse_action, Action, Engine, InterruptReason, Reply, RequestSpec, Step, UiModel,
};

const USAGE: &str = "\
Usage: w6-view --mode native|package --port N

Native GTK 3 channel view for the W6 /history and /events fixture.

Options:
  --mode native|package   hand-written or package-driven request binding
  --port N                loopback fixture port (1-65535)
  -h, --help              show this help

stdin: one JSON object per line, {\"action\":\"a\"|\"b\"|\"older\"|\"events\"|
       \"disable\"|\"handoff\"|\"restore\"|\"quit\"}
stdout: one flushed reply per action line:
       {\"ok\":bool,\"snapshot\":Snapshot|null,\"focus\":string,
        \"anchor\":id|null,\"handoff\":bool,\"error\":string|null}
";

#[derive(Debug, Clone, Copy)]
struct Config {
    mode: Mode,
    port: u16,
}

fn parse_args(args: &[String]) -> Result<Option<Config>, String> {
    let mut mode = None;
    let mut port = None;
    let mut help = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => {
                help = true;
                index += 1;
            }
            "--mode" => {
                if mode.is_some() {
                    return Err("--mode may only be supplied once".into());
                }
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing value for --mode".to_string())?;
                mode = Some(match value.as_str() {
                    "native" => Mode::Native,
                    "package" => Mode::Package,
                    _ => return Err("--mode must be native or package".into()),
                });
                index += 2;
            }
            "--port" => {
                if port.is_some() {
                    return Err("--port may only be supplied once".into());
                }
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing value for --port".to_string())?;
                let parsed = value
                    .parse::<u16>()
                    .map_err(|_| "--port must be an integer between 1 and 65535".to_string())?;
                if parsed == 0 {
                    return Err("--port must be between 1 and 65535".into());
                }
                port = Some(parsed);
                index += 2;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if help {
        return Ok(None);
    }
    let mode = mode.ok_or_else(|| "--mode native|package is required".to_string())?;
    let port = port.ok_or_else(|| "--port N is required".to_string())?;
    Ok(Some(Config { mode, port }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Stdin,
    Gui,
}

#[derive(Debug, Clone)]
enum Incoming {
    Action(Action),
    Invalid(String),
    Eof,
}

#[derive(Debug, Clone)]
struct QueueItem {
    incoming: Incoming,
    source: Source,
    epoch: u64,
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum InterruptKind {
    None = 0,
    Disabled = 1,
    Handoff = 2,
    Quit = 3,
}

impl InterruptKind {
    fn from_action(action: Action) -> Self {
        match action {
            Action::Disable => InterruptKind::Disabled,
            Action::Handoff => InterruptKind::Handoff,
            Action::Quit => InterruptKind::Quit,
            _ => InterruptKind::None,
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => InterruptKind::Disabled,
            2 => InterruptKind::Handoff,
            3 => InterruptKind::Quit,
            _ => InterruptKind::None,
        }
    }

    fn reason(self) -> InterruptReason {
        match self {
            InterruptKind::Disabled => InterruptReason::Disabled,
            InterruptKind::Handoff => InterruptReason::Handoff,
            InterruptKind::Quit | InterruptKind::None => InterruptReason::Quit,
        }
    }

    fn message(self) -> &'static str {
        match self {
            InterruptKind::Disabled => "disabled",
            InterruptKind::Handoff => "handed off",
            InterruptKind::Quit | InterruptKind::None => "cancelled by quit",
        }
    }
}

/// Shared preemption gate. `publish` serializes epoch bumps against engine
/// mutation plus GTK publication, so a delayed response that lands after a
/// disable/handoff is invalidated before it can paint.
struct Control {
    epoch: AtomicU64,
    reason: AtomicU8,
    publish: Mutex<()>,
    gui_preempt_pending: AtomicUsize,
    gui_reason: AtomicU8,
    queue_tx: mpsc::Sender<QueueItem>,
}

impl Control {
    /// Called by the stdin reader for disable/handoff/quit. It bumps the epoch
    /// and records the reason before the action is queued, ahead of any GTK
    /// update for this action.
    fn bump_epoch(&self, kind: InterruptKind) -> u64 {
        let _guard = self
            .publish
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.reason.store(kind as u8, Ordering::SeqCst);
        self.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn submit_gui(&self, action: Action) {
        if action.is_preempt() {
            self.gui_reason
                .store(InterruptKind::from_action(action) as u8, Ordering::SeqCst);
            self.gui_preempt_pending.fetch_add(1, Ordering::SeqCst);
        }
        let epoch = self.epoch.load(Ordering::SeqCst);
        let _ = self.queue_tx.send(QueueItem {
            incoming: Incoming::Action(action),
            source: Source::Gui,
            epoch,
        });
    }
}

fn write_reply(out: &mut io::StdoutLock<'_>, reply: &Reply) {
    if let Ok(mut line) = serde_json::to_vec(reply) {
        line.push(b'\n');
        let _ = out.write_all(&line);
        let _ = out.flush();
    }
}

fn apply_ui(ui_addr: usize, engine: &Engine, last_focus: &mut String) -> String {
    let model = engine.ui_model();
    let fallback = model.desired_focus.clone();
    let applied = gtk::apply_from_thread(ui_addr, model, fallback);
    *last_focus = applied.focus.clone();
    applied.focus
}

fn reader_loop(control: Arc<Control>) {
    let stdin = io::stdin();
    let mut lines = BufReader::new(stdin.lock()).lines();
    loop {
        match lines.next() {
            Some(Ok(line)) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match parse_action(trimmed) {
                    Ok(action) => {
                        let (epoch, incoming) = if action.is_preempt() {
                            let kind = InterruptKind::from_action(action);
                            (control.bump_epoch(kind), Incoming::Action(action))
                        } else {
                            (
                                control.epoch.load(Ordering::SeqCst),
                                Incoming::Action(action),
                            )
                        };
                        if control
                            .queue_tx
                            .send(QueueItem {
                                incoming,
                                source: Source::Stdin,
                                epoch,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(message) => {
                        let epoch = control.epoch.load(Ordering::SeqCst);
                        if control
                            .queue_tx
                            .send(QueueItem {
                                incoming: Incoming::Invalid(message),
                                source: Source::Stdin,
                                epoch,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            Some(Err(_)) | None => {
                let epoch = control.epoch.load(Ordering::SeqCst);
                let _ = control.queue_tx.send(QueueItem {
                    incoming: Incoming::Eof,
                    source: Source::Stdin,
                    epoch,
                });
                return;
            }
        }
    }
}

fn current_reason(control: &Control) -> InterruptKind {
    InterruptKind::from_u8(control.reason.load(Ordering::SeqCst))
}

fn controller_loop(
    ui_addr: usize,
    mut engine: Engine,
    control: Arc<Control>,
    queue_rx: mpsc::Receiver<QueueItem>,
    mut last_focus: String,
) {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    loop {
        let item = match queue_rx.recv() {
            Ok(item) => item,
            Err(_) => {
                gtk::quit_main_loop();
                return;
            }
        };

        let action = match item.incoming.clone() {
            Incoming::Invalid(message) => {
                if item.source == Source::Stdin {
                    let reply = Reply {
                        ok: false,
                        snapshot: engine.current_snapshot(),
                        focus: last_focus.clone(),
                        anchor: engine.current_anchor(),
                        handoff: engine.handoff_flag(),
                        error: Some(message),
                    };
                    write_reply(&mut out, &reply);
                }
                continue;
            }
            Incoming::Eof => {
                gtk::quit_main_loop();
                return;
            }
            Incoming::Action(action) => action,
        };

        // Quit and preempting lifecycle actions.
        if action.is_preempt() {
            let guard = control
                .publish
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if item.source == Source::Gui && control.gui_preempt_pending.load(Ordering::SeqCst) > 0
            {
                control.gui_preempt_pending.fetch_sub(1, Ordering::SeqCst);
                control
                    .reason
                    .store(InterruptKind::from_action(action) as u8, Ordering::SeqCst);
                control.epoch.fetch_add(1, Ordering::SeqCst);
            }
            if action == Action::Quit {
                let mut reply = match engine.prepare(Action::Quit) {
                    Ok(Step::Ready { reply, .. }) => reply,
                    Ok(Step::Fetch(_)) => Reply::error(
                        "quit cannot issue a request",
                        last_focus.clone(),
                        engine.handoff_flag(),
                    ),
                    Err(error) => Reply::error(error, last_focus.clone(), engine.handoff_flag()),
                };
                reply.focus = last_focus.clone();
                drop(guard);
                if item.source == Source::Stdin {
                    write_reply(&mut out, &reply);
                }
                gtk::quit_main_loop();
                return;
            }
            let step = match engine.prepare(action) {
                Ok(step) => step,
                Err(error) => {
                    drop(guard);
                    if item.source == Source::Stdin {
                        let reply = Reply::error(error, last_focus.clone(), engine.handoff_flag());
                        write_reply(&mut out, &reply);
                    }
                    continue;
                }
            };
            let mut reply = match step {
                Step::Ready { reply, update_ui } => {
                    if update_ui {
                        let focus = apply_ui(ui_addr, &engine, &mut last_focus);
                        let mut reply = reply;
                        reply.focus = focus;
                        reply
                    } else {
                        let mut reply = reply;
                        reply.focus = last_focus.clone();
                        reply
                    }
                }
                Step::Fetch(spec) => {
                    // Preempt actions never issue requests. If an engine bug
                    // produced a fetch here, abort it without touching the URL.
                    let reply = engine.abort_pending(&spec, InterruptReason::Quit);
                    let focus = apply_ui(ui_addr, &engine, &mut last_focus);
                    let mut reply = reply;
                    reply.focus = focus;
                    reply
                }
            };
            reply.anchor = if reply.ok {
                engine.current_anchor()
            } else {
                reply.anchor
            };
            drop(guard);
            if item.source == Source::Stdin {
                write_reply(&mut out, &reply);
            }
            continue;
        }

        // Normal action. Check the enqueue-time epoch under the publish lock:
        // an older normal action queued ahead of a disable is cancelled without
        // a request, and a stale GUI action is dropped silently.
        let guard = control
            .publish
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if control.epoch.load(Ordering::SeqCst) != item.epoch {
            let reason = current_reason(&control);
            drop(guard);
            if item.source == Source::Stdin {
                let reply = Reply::error(
                    reason.message(),
                    last_focus.clone(),
                    matches!(reason, InterruptKind::Disabled | InterruptKind::Handoff),
                );
                write_reply(&mut out, &reply);
            }
            continue;
        }
        let step = match engine.prepare(action) {
            Ok(step) => step,
            Err(error) => {
                drop(guard);
                if item.source == Source::Stdin {
                    let reply = Reply::error(error, last_focus.clone(), engine.handoff_flag());
                    write_reply(&mut out, &reply);
                }
                continue;
            }
        };

        match step {
            Step::Ready {
                mut reply,
                update_ui,
            } => {
                if update_ui {
                    let focus = apply_ui(ui_addr, &engine, &mut last_focus);
                    reply.focus = focus;
                } else {
                    reply.focus = last_focus.clone();
                }
                drop(guard);
                if item.source == Source::Stdin {
                    write_reply(&mut out, &reply);
                }
            }
            Step::Fetch(spec) => {
                // Paint the loading/disabled state while still serialized.
                let _ = apply_ui(ui_addr, &engine, &mut last_focus);
                let (result_tx, result_rx) = mpsc::channel::<Result<Value, String>>();
                let thread_spec: RequestSpec = spec.clone();
                thread::spawn(move || {
                    let result = fetch_request(&thread_spec);
                    let _ = result_tx.send(result);
                });
                drop(guard);

                let mut completed: Option<Result<Value, String>> = None;
                loop {
                    // Reader preemption already bumped the epoch.
                    if control.epoch.load(Ordering::SeqCst) != item.epoch {
                        break;
                    }
                    // GUI preemption arrives on the GTK main thread; consume
                    // one pending signal here and bump the epoch under the
                    // same publish lock before any response can be published.
                    if control.gui_preempt_pending.load(Ordering::SeqCst) > 0 {
                        let gate = control
                            .publish
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        if control.gui_preempt_pending.load(Ordering::SeqCst) > 0 {
                            control.gui_preempt_pending.fetch_sub(1, Ordering::SeqCst);
                            control
                                .reason
                                .store(control.gui_reason.load(Ordering::SeqCst), Ordering::SeqCst);
                            control.epoch.fetch_add(1, Ordering::SeqCst);
                        }
                        drop(gate);
                        break;
                    }
                    match result_rx.recv_timeout(Duration::from_millis(5)) {
                        Ok(result) => {
                            completed = Some(result);
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            completed = Some(Err("request worker disconnected".into()));
                            break;
                        }
                    }
                }

                let gate = control
                    .publish
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if let Some(result) = completed {
                    if control.epoch.load(Ordering::SeqCst) == item.epoch {
                        let mut reply = match result {
                            Ok(value) => engine.finish(&spec, value),
                            Err(error) => engine.fail_pending(&spec, error),
                        };
                        let focus = apply_ui(ui_addr, &engine, &mut last_focus);
                        reply.focus = focus;
                        drop(gate);
                        if item.source == Source::Stdin {
                            write_reply(&mut out, &reply);
                        }
                        continue;
                    }
                }
                // Preempted while waiting: discard the late result, mark the
                // pending action cancelled, repaint the cancelled/disabled
                // state (never the stale snapshot), then handle the queued
                // disable/handoff/quit action next.
                let reason = current_reason(&control);
                let mut reply = engine.abort_pending(&spec, reason.reason());
                let focus = apply_ui(ui_addr, &engine, &mut last_focus);
                reply.focus = focus;
                reply.handoff = matches!(reason, InterruptKind::Disabled | InterruptKind::Handoff)
                    || engine.handoff_flag();
                drop(gate);
                if item.source == Source::Stdin {
                    write_reply(&mut out, &reply);
                }
            }
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let config = match parse_args(args)? {
        Some(config) => config,
        None => {
            print!("{USAGE}");
            let _ = io::stdout().flush();
            return Ok(());
        }
    };
    let engine = Engine::new(config.mode, config.port)?;
    let initial_model: UiModel = engine.ui_model();

    let (queue_tx, queue_rx) = mpsc::channel::<QueueItem>();
    let control = Arc::new(Control {
        epoch: AtomicU64::new(0),
        reason: AtomicU8::new(InterruptKind::None as u8),
        publish: Mutex::new(()),
        gui_preempt_pending: AtomicUsize::new(0),
        gui_reason: AtomicU8::new(InterruptKind::None as u8),
        queue_tx,
    });

    let gui_control = Arc::clone(&control);
    let ui = gtk::GtkUi::new(
        Box::new(move |action| gui_control.submit_gui(action)),
        &initial_model,
    )?;
    let ui_addr = ui.raw_addr();
    let initial_focus = gtk::apply_on_main_thread(ui_addr, &initial_model).focus;

    let reader_control = Arc::clone(&control);
    thread::Builder::new()
        .name("w6-stdin".into())
        .spawn(move || reader_loop(reader_control))
        .map_err(|error| format!("failed to start stdin reader: {error}"))?;

    let controller_control = Arc::clone(&control);
    thread::Builder::new()
        .name("w6-controller".into())
        .spawn(move || {
            controller_loop(ui_addr, engine, controller_control, queue_rx, initial_focus)
        })
        .map_err(|error| format!("failed to start controller: {error}"))?;

    ui.run();
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("w6-view: {error}");
            ExitCode::from(2)
        }
    }
}
