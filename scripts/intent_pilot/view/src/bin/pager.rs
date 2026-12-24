//! Native terminal pager pilot.
//!
//! By default this binary speaks a newline-delimited JSON protocol on stdin:
//! each input line is one command and each output line is one JSON response.
//! `--terminal` renders an interactive keyboard view instead, and
//! `--graphical` (feature `graphical`) opens a native X11 view that emits the
//! same JSON pager state on stdout.

use serde_json::Value;
use std::env;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::process::{Command, ExitCode, Stdio};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

const USAGE: &str = "\
Usage: pager [--terminal [--page N] [--total N]]
       pager --graphical [--page N] [--total N]

Native pager widget pilot.

Line JSON protocol (stdin/stdout):
  {\"action\":\"render\",\"page\":1,\"total\":3}
  {\"action\":\"next\"}
  {\"action\":\"prev\"}
  {\"action\":\"disable\"}

Options:
  --terminal   Interactive keyboard view (Next: n/l/right/space/enter,
               Previous: p/h/left, Disable/fallback: d, Quit: q)
  --graphical  Native X11 window (requires building with --features graphical).
               Emits the initial and each changed pager JSON state line,
               flushed, on stdout. Next: n/j/l/right/space/enter,
               Previous: p/k/h/left, Disable: d, Close: q/Esc/window close;
               mouse buttons also work. Disable emits {\"mode\":\"engine\"}.
  --page N     Initial page for --terminal/--graphical
  --total N    Initial total pages for --terminal/--graphical
  -h, --help   Show this help
";

#[cfg(feature = "graphical")]
#[path = "pager/graphical.rs"]
mod graphical;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pager {
    page: i64,
    total: i64,
}

impl Pager {
    fn new() -> Self {
        Self { page: 1, total: 1 }
    }

    fn with_bounds(page: f64, total: f64) -> Result<Self, String> {
        let (page, total) = normalize(page, total)?;
        Ok(Self { page, total })
    }

    fn status(&self) -> String {
        format!("Page {} of {}", self.page, self.total)
    }

    fn render(&mut self, page: f64, total: f64) -> Result<Response, String> {
        let (page, total) = normalize(page, total)?;
        self.page = page;
        self.total = total;
        Ok(self.response(None))
    }

    fn next(&mut self) -> Response {
        if self.next_disabled() {
            return self.response(None);
        }
        self.page += 1;
        let callback = self.page;
        self.response(Some(callback))
    }

    fn prev(&mut self) -> Response {
        if self.prev_disabled() {
            return self.response(None);
        }
        self.page -= 1;
        let callback = self.page;
        self.response(Some(callback))
    }

    fn prev_disabled(&self) -> bool {
        self.page <= 1
    }

    fn next_disabled(&self) -> bool {
        self.page >= self.total
    }

    fn response(&self, callback: Option<i64>) -> Response {
        Response::Native {
            page: self.page,
            total: self.total,
            status: self.status(),
            prev_disabled: self.prev_disabled(),
            next_disabled: self.next_disabled(),
            callback,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Response {
    Native {
        page: i64,
        total: i64,
        status: String,
        prev_disabled: bool,
        next_disabled: bool,
        callback: Option<i64>,
    },
    Engine,
}

impl Response {
    fn line(&self) -> String {
        match self {
            Response::Native {
                page,
                total,
                status,
                prev_disabled,
                next_disabled,
                callback,
            } => {
                let callback = callback
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "null".to_string());
                format!(
                    "{{\"page\":{page},\"total\":{total},\"status\":\"{status}\",\"prev_disabled\":{prev_disabled},\"next_disabled\":{next_disabled},\"callback\":{callback},\"mode\":\"native\"}}"
                )
            }
            Response::Engine => "{\"mode\":\"engine\"}".to_string(),
        }
    }
}

/// Normalize bounds like `components/pager.js` over a bounded integer domain.
fn normalize(page: f64, total: f64) -> Result<(i64, i64), String> {
    if !page.is_finite() || !total.is_finite() {
        return Err("page and total must be finite numbers".into());
    }

    let total_floor = total.floor();
    let total = if total_floor < 1.0 {
        1
    } else if total_floor > MAX_SAFE_INTEGER {
        return Err("total is outside the bounded integer domain".into());
    } else {
        total_floor as i64
    };

    let page_floor = page.floor();
    let page = if page_floor < 1.0 {
        1
    } else if page_floor > total as f64 {
        total
    } else {
        page_floor as i64
    };

    Ok((page, total))
}

fn number(value: &Value, field: &str) -> Result<f64, String> {
    let number = value
        .as_f64()
        .filter(|number| number.is_finite())
        .ok_or_else(|| format!("`{field}` must be a number"))?;
    Ok(number)
}

fn reject_unknown_fields(
    obj: &serde_json::Map<String, Value>,
    allowed: &[&str],
) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown field `{key}`"));
        }
    }
    Ok(())
}

enum CommandInput {
    Render(f64, f64),
    Next,
    Prev,
    Disable,
}

fn parse_command(line: &str) -> Result<CommandInput, String> {
    let value: Value =
        serde_json::from_str(line).map_err(|error| format!("invalid JSON: {error}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "command must be a JSON object".to_string())?;
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or non-string `action`".to_string())?;

    match action {
        "render" => {
            reject_unknown_fields(obj, &["action", "page", "total"])?;
            let page = number(
                obj.get("page")
                    .ok_or_else(|| "missing field `page`".to_string())?,
                "page",
            )?;
            let total = number(
                obj.get("total")
                    .ok_or_else(|| "missing field `total`".to_string())?,
                "total",
            )?;
            Ok(CommandInput::Render(page, total))
        }
        "next" => {
            reject_unknown_fields(obj, &["action"])?;
            Ok(CommandInput::Next)
        }
        "prev" => {
            reject_unknown_fields(obj, &["action"])?;
            Ok(CommandInput::Prev)
        }
        "disable" => {
            reject_unknown_fields(obj, &["action"])?;
            Ok(CommandInput::Disable)
        }
        other => Err(format!("unknown action `{other}`")),
    }
}

fn apply_line(pager: &mut Pager, native: &mut bool, line: &str) -> Response {
    if !*native {
        return Response::Engine;
    }
    let command = match parse_command(line) {
        Ok(command) => command,
        Err(_) => {
            *native = false;
            return Response::Engine;
        }
    };
    match command {
        CommandInput::Render(page, total) => match pager.render(page, total) {
            Ok(response) => response,
            Err(_) => {
                *native = false;
                Response::Engine
            }
        },
        CommandInput::Next => pager.next(),
        CommandInput::Prev => pager.prev(),
        CommandInput::Disable => {
            *native = false;
            Response::Engine
        }
    }
}

fn run_protocol() -> ExitCode {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut stdout = io::stdout().lock();
    let mut pager = Pager::new();
    let mut native = true;
    let mut line = String::new();

    loop {
        line.clear();
        match input.by_ref().take(4097).read_line(&mut line) {
            Ok(0) => return ExitCode::SUCCESS,
            Ok(n) if n > 4096 => {
                let _ = write_line(&mut stdout, &Response::Engine);
                return ExitCode::FAILURE;
            }
            Ok(_) => {}
            Err(_) => {
                if write_line(&mut stdout, &Response::Engine).is_err() {
                    return ExitCode::SUCCESS;
                }
                return ExitCode::from(1);
            }
        }
        let response = apply_line(&mut pager, &mut native, &line);
        if write_line(&mut stdout, &response).is_err() {
            return ExitCode::SUCCESS;
        }
    }
}

fn write_line(stdout: &mut impl Write, response: &Response) -> io::Result<()> {
    writeln!(stdout, "{}", response.line())?;
    stdout.flush()
}

struct RawTerminal {
    saved: Option<String>,
}

impl RawTerminal {
    fn enter() -> Self {
        if !io::stdin().is_terminal() {
            return Self { saved: None };
        }
        let Some(saved) = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()
            .ok()
            .filter(|s| s.status.success())
            .and_then(|s| String::from_utf8(s.stdout).ok())
        else {
            return Self { saved: None };
        };
        let active = Command::new("stty")
            .args(["-echo", "-icanon", "-isig", "min", "1", "time", "0"])
            .stdin(Stdio::inherit())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        Self {
            saved: active.then_some(saved),
        }
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        if let Some(saved) = &self.saved {
            let _ = Command::new("stty")
                .arg(saved.trim())
                .stdin(Stdio::inherit())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn paint_terminal(stdout: &mut impl Write, pager: &Pager) -> io::Result<()> {
    write!(stdout, "\x1b[2J\x1b[H")?;
    writeln!(stdout, "Ozma Pager")?;
    writeln!(
        stdout,
        "Previous: {}",
        if pager.prev_disabled() {
            "disabled"
        } else {
            "enabled"
        }
    )?;
    writeln!(stdout, "{}", pager.status())?;
    writeln!(
        stdout,
        "Next: {}",
        if pager.next_disabled() {
            "disabled"
        } else {
            "enabled"
        }
    )?;
    writeln!(stdout, "[mode: native]")?;
    stdout.flush()
}

fn paint_engine(stdout: &mut impl Write) -> io::Result<()> {
    write!(stdout, "\x1b[2J\x1b[H")?;
    writeln!(stdout, "[mode: engine]")?;
    stdout.flush()
}

fn run_terminal(mut pager: Pager) -> ExitCode {
    let _raw = RawTerminal::enter();
    let mut stdout = io::stdout().lock();
    if paint_terminal(&mut stdout, &pager).is_err() {
        return ExitCode::SUCCESS;
    }

    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut byte = [0u8; 1];
    loop {
        match input.read(&mut byte) {
            Ok(0) => return ExitCode::SUCCESS,
            Ok(_) => {}
            Err(_) => return ExitCode::SUCCESS,
        }
        let mut paint = true;
        let mut disabled = false;
        let mut quit = false;
        match byte[0] {
            b'q' | b'Q' | 0x03 | 0x04 => quit = true,
            0x1b => {
                let mut second = [0u8; 1];
                if input.read(&mut second).unwrap_or(0) == 0 {
                    return ExitCode::SUCCESS;
                }
                if second[0] == b'[' || second[0] == b'O' {
                    let mut third = [0u8; 1];
                    if input.read(&mut third).unwrap_or(0) == 0 {
                        return ExitCode::SUCCESS;
                    }
                    match third[0] {
                        b'C' => {
                            let _ = pager.next();
                        }
                        b'D' => {
                            let _ = pager.prev();
                        }
                        _ => paint = false,
                    }
                } else if second[0] == b'q' || second[0] == b'Q' {
                    quit = true;
                } else if second[0] == b'n' || second[0] == b'N' {
                    let _ = pager.next();
                } else if second[0] == b'p' || second[0] == b'P' {
                    let _ = pager.prev();
                } else {
                    paint = false;
                }
            }
            b'n' | b'N' | b'l' | b'L' | b'j' | b'J' | b' ' | b'\r' | b'\n' => {
                let _ = pager.next();
            }
            b'p' | b'P' | b'h' | b'H' | b'k' | b'K' => {
                let _ = pager.prev();
            }
            b'd' | b'D' => {
                disabled = true;
            }
            _ => paint = false,
        }
        if quit {
            return ExitCode::SUCCESS;
        }
        if disabled {
            if paint_engine(&mut stdout).is_err() {
                return ExitCode::SUCCESS;
            }
            return ExitCode::SUCCESS;
        }
        if paint && paint_terminal(&mut stdout, &pager).is_err() {
            return ExitCode::SUCCESS;
        }
    }
}

struct Options {
    terminal: bool,
    graphical: bool,
    page: Option<f64>,
    total: Option<f64>,
    help: bool,
}

fn parse_bound(flag: &str, value: &str) -> Result<f64, String> {
    let parsed: f64 = value
        .parse()
        .map_err(|_| format!("{flag} must be a number"))?;
    if !parsed.is_finite() {
        return Err(format!("{flag} must be a finite number"));
    }
    Ok(parsed)
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        terminal: false,
        graphical: false,
        page: None,
        total: None,
        help: false,
    };
    let mut positional = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => {
                options.help = true;
                index += 1;
            }
            "--terminal" => {
                options.terminal = true;
                index += 1;
            }
            "--graphical" => {
                options.graphical = true;
                index += 1;
            }
            "--page" => {
                if options.page.is_some() {
                    return Err("--page may only be supplied once".into());
                }
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing value for --page".to_string())?;
                options.page = Some(parse_bound("--page", value)?);
                index += 2;
            }
            _ if arg.starts_with("--page=") => {
                if options.page.is_some() {
                    return Err("--page may only be supplied once".into());
                }
                options.page = Some(parse_bound("--page", &arg["--page=".len()..])?);
                index += 1;
            }
            "--total" => {
                if options.total.is_some() {
                    return Err("--total may only be supplied once".into());
                }
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing value for --total".to_string())?;
                options.total = Some(parse_bound("--total", value)?);
                index += 2;
            }
            _ if arg.starts_with("--total=") => {
                if options.total.is_some() {
                    return Err("--total may only be supplied once".into());
                }
                options.total = Some(parse_bound("--total", &arg["--total=".len()..])?);
                index += 1;
            }
            _ if arg.starts_with('-') => return Err(format!("unknown argument: {arg}")),
            _ => {
                positional.push(arg.to_string());
                index += 1;
            }
        }
    }
    if options.terminal && options.graphical {
        return Err("--terminal and --graphical cannot be combined".into());
    }
    if !positional.is_empty() {
        if !(options.terminal || options.graphical) || positional.len() != 2 {
            return Err(format!("unexpected argument: {}", positional[0]));
        }
        if options.page.is_none() {
            options.page = Some(parse_bound("page", &positional[0])?);
        }
        if options.total.is_none() {
            options.total = Some(parse_bound("total", &positional[1])?);
        }
    }
    if !options.terminal && !options.graphical && (options.page.is_some() || options.total.is_some()) {
        return Err("--page and --total require --terminal or --graphical".into());
    }
    Ok(options)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("pager: {error}");
            return ExitCode::from(2);
        }
    };
    if options.help {
        print!("{USAGE}");
        let _ = io::stdout().flush();
        return ExitCode::SUCCESS;
    }
    if options.graphical {
        #[cfg(not(feature = "graphical"))]
        {
            eprintln!("pager: --graphical requires building with `--features graphical`");
            return ExitCode::from(2);
        }
        #[cfg(feature = "graphical")]
        {
            let page = options.page.unwrap_or(1.0);
            let total = options.total.unwrap_or(1.0);
            return match Pager::with_bounds(page, total) {
                Ok(pager) => match graphical::run(pager) {
                    Ok(code) => code,
                    Err(error) => {
                        eprintln!("pager: {error}");
                        ExitCode::from(2)
                    }
                },
                Err(error) => {
                    eprintln!("pager: {error}");
                    ExitCode::from(2)
                }
            };
        }
    }
    if !options.terminal {
        return run_protocol();
    }
    let page = options.page.unwrap_or(1.0);
    let total = options.total.unwrap_or(1.0);
    match Pager::with_bounds(page, total) {
        Ok(pager) => run_terminal(pager),
        Err(error) => {
            eprintln!("pager: {error}");
            ExitCode::from(2)
        }
    }
}
