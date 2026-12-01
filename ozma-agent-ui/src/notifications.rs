//! Cross-platform OS notifications and login autostart helpers.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use tracing::{debug, warn};

/// Notification urgency level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationUrgency {
    /// Standard informational notification.
    Normal,
    /// High-priority / approval-required notification.
    Critical,
}

/// Platform-agnostic desktop notification payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsNotification {
    /// Short notification title.
    pub title: String,
    /// Notification body text.
    pub body: String,
    /// Urgency level.
    pub urgency: NotificationUrgency,
}

impl OsNotification {
    /// Construct a new notification.
    pub fn new(
        title: impl Into<String>,
        body: impl Into<String>,
        urgency: NotificationUrgency,
    ) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            urgency,
        }
    }
}

/// Target operating system for command/file formatting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetOs {
    /// Linux (freedesktop `notify-send` + XDG autostart `.desktop`).
    Linux,
    /// macOS (`osascript` + `LaunchAgents/*.plist`).
    MacOs,
    /// Windows (`powershell.exe` toast + `HKCU\...\Run` via `reg.exe`).
    Windows,
}

impl TargetOs {
    /// Current compile-time target OS.
    pub fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            TargetOs::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            TargetOs::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            TargetOs::Linux
        }
    }
}

/// Argv-only command specification (never passed through a shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// Executable name or path.
    pub program: String,
    /// Exact argument vector.
    pub args: Vec<String>,
}

impl CommandSpec {
    /// Execute this command directly without shell interpolation.
    pub fn spawn_and_wait(&self) -> Result<()> {
        const MAX_COMMAND_OUTPUT_BYTES: usize = 64 * 1024;
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to execute {}", self.program))?;
        let stdout = child.stdout.take().expect("stdout was piped");
        let stderr = child.stderr.take().expect("stderr was piped");
        let stdout_thread = thread::spawn(move || read_bounded(stdout, MAX_COMMAND_OUTPUT_BYTES));
        let stderr_thread = thread::spawn(move || read_bounded(stderr, MAX_COMMAND_OUTPUT_BYTES));
        let output = child.wait().context("wait for notification command")?;
        let _stdout = stdout_thread
            .join()
            .map_err(|_| anyhow::anyhow!("notification stdout reader panicked"))??;
        let stderr = stderr_thread
            .join()
            .map_err(|_| anyhow::anyhow!("notification stderr reader panicked"))??;
        if !output.success() {
            anyhow::bail!(
                "{} exited with {}: {}",
                self.program,
                output,
                String::from_utf8_lossy(&stderr).trim()
            );
        }
        Ok(())
    }
}

fn read_bounded<R: Read>(reader: R, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bytes.truncate(limit);
        bytes.extend_from_slice(b" [output truncated]");
    }
    Ok(bytes)
}

fn run_status_bounded(program: &str, args: &[&str]) -> Result<bool> {
    const MAX_COMMAND_OUTPUT_BYTES: usize = 64 * 1024;
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to execute {program}"))?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");
    let stdout_thread = thread::spawn(move || read_bounded(stdout, MAX_COMMAND_OUTPUT_BYTES));
    let stderr_thread = thread::spawn(move || read_bounded(stderr, MAX_COMMAND_OUTPUT_BYTES));
    let status = child.wait().context("wait for status command")?;
    stdout_thread
        .join()
        .map_err(|_| anyhow::anyhow!("status stdout reader panicked"))??;
    stderr_thread
        .join()
        .map_err(|_| anyhow::anyhow!("status stderr reader panicked"))??;
    Ok(status.success())
}

/// Escape a string for inclusion inside an AppleScript double-quoted literal.
fn escape_applescript(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], " ")
}

/// Escape a string for inclusion inside XML text nodes (Windows Toast XML).
fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Build an argv-only [`CommandSpec`] to display an OS notification on `os`.
pub fn build_notify_command(os: TargetOs, notification: &OsNotification) -> CommandSpec {
    match os {
        TargetOs::Linux => {
            let urgency = match notification.urgency {
                NotificationUrgency::Normal => "normal",
                NotificationUrgency::Critical => "critical",
            };
            CommandSpec {
                program: "notify-send".to_string(),
                args: vec![
                    "--app-name=Ozma Agent".to_string(),
                    format!("--urgency={urgency}"),
                    notification.title.clone(),
                    notification.body.clone(),
                ],
            }
        }
        TargetOs::MacOs => {
            let title = escape_applescript(&notification.title);
            let body = escape_applescript(&notification.body);
            let script = format!("display notification \"{body}\" with title \"{title}\"");
            CommandSpec {
                program: "osascript".to_string(),
                args: vec!["-e".to_string(), script],
            }
        }
        TargetOs::Windows => {
            let title = escape_xml(&notification.title);
            let body = escape_xml(&notification.body);
            let script = format!(
                "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
                 $xml = [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime]::new(); \
                 $xml.LoadXml('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">{title}</text><text id=\"2\">{body}</text></binding></visual></toast>'); \
                 $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
                 [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Ozma Agent').Show($toast)"
            );
            CommandSpec {
                program: "powershell.exe".to_string(),
                args: vec![
                    "-NoProfile".to_string(),
                    "-NonInteractive".to_string(),
                    "-Command".to_string(),
                    script,
                ],
            }
        }
    }
}

/// Render an XDG autostart `.desktop` file for Linux.
pub fn render_xdg_desktop_entry(app_name: &str, exec_path: &Path) -> String {
    let exec = exec_path.display();
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={app_name}\n\
         Exec=\"{exec}\"\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// Render a macOS `LaunchAgents` `.plist` file.
pub fn render_macos_launch_agent_plist(label: &str, exec_path: &Path) -> String {
    let label_xml = escape_xml(label);
    let exec_xml = escape_xml(&exec_path.display().to_string());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>Label</key>\n\
           <string>{label_xml}</string>\n\
           <key>ProgramArguments</key>\n\
           <array>\n\
             <string>{exec_xml}</string>\n\
           </array>\n\
           <key>RunAtLoad</key>\n\
           <true/>\n\
         </dict>\n\
         </plist>\n"
    )
}

const WINDOWS_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Build an argv-only `reg.exe` command to register/unregister Windows autostart.
pub fn build_windows_autostart_command(
    app_name: &str,
    exec_path: Option<&Path>,
    enable: bool,
) -> CommandSpec {
    if enable {
        let exe = exec_path
            .map(|p| format!("\"{}\"", p.display()))
            .unwrap_or_default();
        CommandSpec {
            program: "reg.exe".to_string(),
            args: vec![
                "add".to_string(),
                WINDOWS_RUN_KEY.to_string(),
                "/v".to_string(),
                app_name.to_string(),
                "/t".to_string(),
                "REG_SZ".to_string(),
                "/d".to_string(),
                exe,
                "/f".to_string(),
            ],
        }
    } else {
        CommandSpec {
            program: "reg.exe".to_string(),
            args: vec![
                "delete".to_string(),
                WINDOWS_RUN_KEY.to_string(),
                "/v".to_string(),
                app_name.to_string(),
                "/f".to_string(),
            ],
        }
    }
}

/// Abstraction over OS notifications and login autostart management.
pub trait NotificationBackend: Send + Sync {
    /// Display a desktop notification.
    fn send(&self, notification: &OsNotification) -> Result<()>;

    /// Register `app_name` to launch at user login.
    fn register_autostart(&self, app_name: &str, exec_path: &Path) -> Result<()>;

    /// Remove `app_name` from login autostart.
    fn unregister_autostart(&self, app_name: &str) -> Result<()>;

    /// Query whether `app_name` is currently registered for autostart.
    fn is_autostart_enabled(&self, app_name: &str) -> Result<bool>;
}

/// In-memory notification & autostart backend for headless mode and tests.
#[derive(Debug, Default, Clone)]
pub struct FakeNotificationBackend {
    sent: Arc<Mutex<Vec<OsNotification>>>,
    autostart: Arc<Mutex<HashMap<String, PathBuf>>>,
}

impl FakeNotificationBackend {
    /// Create a new empty fake backend.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all notifications sent through this backend.
    pub fn sent_notifications(&self) -> Vec<OsNotification> {
        self.sent.lock().expect("lock poisoned").clone()
    }

    /// Registered autostart path for `app_name`, if any.
    pub fn autostart_path(&self, app_name: &str) -> Option<PathBuf> {
        self.autostart
            .lock()
            .expect("lock poisoned")
            .get(app_name)
            .cloned()
    }
}

impl NotificationBackend for FakeNotificationBackend {
    fn send(&self, notification: &OsNotification) -> Result<()> {
        self.sent
            .lock()
            .expect("lock poisoned")
            .push(notification.clone());
        Ok(())
    }

    fn register_autostart(&self, app_name: &str, exec_path: &Path) -> Result<()> {
        self.autostart
            .lock()
            .expect("lock poisoned")
            .insert(app_name.to_string(), exec_path.to_path_buf());
        Ok(())
    }

    fn unregister_autostart(&self, app_name: &str) -> Result<()> {
        self.autostart
            .lock()
            .expect("lock poisoned")
            .remove(app_name);
        Ok(())
    }

    fn is_autostart_enabled(&self, app_name: &str) -> Result<bool> {
        Ok(self
            .autostart
            .lock()
            .expect("lock poisoned")
            .contains_key(app_name))
    }
}

/// Live OS notification and autostart backend.
#[derive(Debug, Default)]
pub struct SystemNotificationBackend;

impl SystemNotificationBackend {
    /// Create a new live OS notification backend.
    pub fn new() -> Self {
        Self
    }

    fn sanitize_id(app_name: &str) -> String {
        app_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect()
    }

    fn linux_autostart_path(app_name: &str) -> Option<PathBuf> {
        dirs::config_dir().map(|dir| {
            dir.join("autostart")
                .join(format!("{}.desktop", Self::sanitize_id(app_name)))
        })
    }

    fn macos_autostart_path(app_name: &str) -> Option<PathBuf> {
        dirs::home_dir().map(|home| {
            home.join("Library")
                .join("LaunchAgents")
                .join(format!("dev.ozma.{}.plist", Self::sanitize_id(app_name)))
        })
    }
}

impl NotificationBackend for SystemNotificationBackend {
    fn send(&self, notification: &OsNotification) -> Result<()> {
        let spec = build_notify_command(TargetOs::current(), notification);
        debug!(program = %spec.program, "dispatching OS notification");
        if let Err(err) = spec.spawn_and_wait() {
            warn!(error = %err, "failed to display OS notification");
            return Err(err);
        }
        Ok(())
    }

    fn register_autostart(&self, app_name: &str, exec_path: &Path) -> Result<()> {
        match TargetOs::current() {
            TargetOs::Linux => {
                let path = Self::linux_autostart_path(app_name)
                    .context("could not resolve XDG config directory")?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let content = render_xdg_desktop_entry(app_name, exec_path);
                std::fs::write(&path, content)?;
                Ok(())
            }
            TargetOs::MacOs => {
                let path = Self::macos_autostart_path(app_name)
                    .context("could not resolve home directory")?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let label = format!("dev.ozma.{}", Self::sanitize_id(app_name));
                let content = render_macos_launch_agent_plist(&label, exec_path);
                std::fs::write(&path, content)?;
                Ok(())
            }
            TargetOs::Windows => {
                let spec = build_windows_autostart_command(app_name, Some(exec_path), true);
                spec.spawn_and_wait()
            }
        }
    }

    fn unregister_autostart(&self, app_name: &str) -> Result<()> {
        match TargetOs::current() {
            TargetOs::Linux => {
                if let Some(path) = Self::linux_autostart_path(app_name) {
                    if path.exists() {
                        std::fs::remove_file(path)?;
                    }
                }
                Ok(())
            }
            TargetOs::MacOs => {
                if let Some(path) = Self::macos_autostart_path(app_name) {
                    if path.exists() {
                        std::fs::remove_file(path)?;
                    }
                }
                Ok(())
            }
            TargetOs::Windows => {
                let spec = build_windows_autostart_command(app_name, None, false);
                spec.spawn_and_wait()
            }
        }
    }

    fn is_autostart_enabled(&self, app_name: &str) -> Result<bool> {
        match TargetOs::current() {
            TargetOs::Linux => Ok(Self::linux_autostart_path(app_name)
                .map(|p| p.exists())
                .unwrap_or(false)),
            TargetOs::MacOs => Ok(Self::macos_autostart_path(app_name)
                .map(|p| p.exists())
                .unwrap_or(false)),
            TargetOs::Windows => {
                run_status_bounded("reg.exe", &["query", WINDOWS_RUN_KEY, "/v", app_name])
            }
        }
    }
}

/// Construct the appropriate [`NotificationBackend`] for headless or interactive mode.
pub fn default_notification_backend(headless: bool) -> Arc<dyn NotificationBackend> {
    if headless || cfg!(feature = "headless") {
        Arc::new(FakeNotificationBackend::new())
    } else {
        Arc::new(SystemNotificationBackend::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn command_output_is_bounded_with_truncation_marker() {
        let bytes = read_bounded(Cursor::new(vec![b'x'; 65 * 1024]), 64 * 1024).unwrap();
        assert!(bytes.ends_with(b" [output truncated]"));
        assert_eq!(&bytes[..64 * 1024], vec![b'x'; 64 * 1024].as_slice());
    }

    #[cfg(unix)]
    #[test]
    fn status_command_drains_large_output_without_deadlock() {
        let ok = run_status_bounded(
            "sh",
            &["-c", "dd if=/dev/zero bs=131072 count=1 2>/dev/null; :; dd if=/dev/zero bs=131072 count=1 >&2 2>/dev/null; :"],
        )
        .unwrap();
        assert!(ok);
    }

    #[test]
    fn linux_notify_command_uses_argv_without_shell() {
        let notif = OsNotification::new(
            "Approval Required",
            "peer-1 wants remote input $(rm -rf /)",
            NotificationUrgency::Critical,
        );
        let spec = build_notify_command(TargetOs::Linux, &notif);
        assert_eq!(spec.program, "notify-send");
        assert_eq!(
            spec.args,
            vec![
                "--app-name=Ozma Agent",
                "--urgency=critical",
                "Approval Required",
                "peer-1 wants remote input $(rm -rf /)",
            ]
        );
    }

    #[test]
    fn macos_notify_command_escapes_quotes() {
        let notif = OsNotification::new(
            "Ozma \"Alert\"",
            "Allow \"peer-1\"?\nLine2",
            NotificationUrgency::Normal,
        );
        let spec = build_notify_command(TargetOs::MacOs, &notif);
        assert_eq!(spec.program, "osascript");
        assert_eq!(spec.args[0], "-e");
        assert_eq!(
            spec.args[1],
            "display notification \"Allow \\\"peer-1\\\"? Line2\" with title \"Ozma \\\"Alert\\\"\""
        );
    }

    #[test]
    fn windows_notify_command_escapes_xml_and_powershell_quotes() {
        let notif = OsNotification::new(
            "Ozma <Agent>",
            "Peer 'alice' & bob",
            NotificationUrgency::Critical,
        );
        let spec = build_notify_command(TargetOs::Windows, &notif);
        assert_eq!(spec.program, "powershell.exe");
        assert_eq!(spec.args[0], "-NoProfile");
        assert_eq!(spec.args[1], "-NonInteractive");
        assert_eq!(spec.args[2], "-Command");
        assert!(spec.args[3].contains("Ozma &lt;Agent&gt;"));
        assert!(spec.args[3].contains("Peer &apos;alice&apos; &amp; bob"));
    }

    #[test]
    fn xdg_desktop_and_macos_plist_formatting() {
        let exe = Path::new("/usr/local/bin/ozma-agent-ui");
        let desktop = render_xdg_desktop_entry("Ozma Agent", exe);
        assert!(desktop.contains("[Desktop Entry]"));
        assert!(desktop.contains("Name=Ozma Agent"));
        assert!(desktop.contains("Exec=\"/usr/local/bin/ozma-agent-ui\""));
        assert!(desktop.contains("X-GNOME-Autostart-enabled=true"));

        let plist = render_macos_launch_agent_plist("dev.ozma.agent-ui", exe);
        assert!(plist.contains("<string>dev.ozma.agent-ui</string>"));
        assert!(plist.contains("<string>/usr/local/bin/ozma-agent-ui</string>"));
        assert!(plist.contains("<true/>"));
    }

    #[test]
    fn windows_reg_autostart_commands() {
        let exe = Path::new(r"C:\Program Files\Ozma\ozma-agent-ui.exe");
        let add = build_windows_autostart_command("OzmaAgentUI", Some(exe), true);
        assert_eq!(add.program, "reg.exe");
        assert_eq!(
            add.args,
            vec![
                "add",
                WINDOWS_RUN_KEY,
                "/v",
                "OzmaAgentUI",
                "/t",
                "REG_SZ",
                "/d",
                r#""C:\Program Files\Ozma\ozma-agent-ui.exe""#,
                "/f",
            ]
        );

        let del = build_windows_autostart_command("OzmaAgentUI", None, false);
        assert_eq!(del.program, "reg.exe");
        assert_eq!(
            del.args,
            vec!["delete", WINDOWS_RUN_KEY, "/v", "OzmaAgentUI", "/f"]
        );
    }

    #[test]
    fn fake_backend_records_notifications_and_autostart() {
        let backend = FakeNotificationBackend::new();
        let notif = OsNotification::new("Title", "Body", NotificationUrgency::Normal);
        backend.send(&notif).unwrap();
        assert_eq!(backend.sent_notifications(), vec![notif]);

        let exe = Path::new("/opt/ozma/ozma-agent-ui");
        assert!(!backend.is_autostart_enabled("ozma-agent-ui").unwrap());
        backend.register_autostart("ozma-agent-ui", exe).unwrap();
        assert!(backend.is_autostart_enabled("ozma-agent-ui").unwrap());
        assert_eq!(
            backend.autostart_path("ozma-agent-ui"),
            Some(exe.to_path_buf())
        );
        backend.unregister_autostart("ozma-agent-ui").unwrap();
        assert!(!backend.is_autostart_enabled("ozma-agent-ui").unwrap());
    }
}
