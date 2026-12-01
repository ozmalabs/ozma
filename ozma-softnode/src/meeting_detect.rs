//! Meeting detection — process scanning + ICS calendar enrichment.
//!
//! # Design
//! - [`MeetingDetector`] owns a Tokio task that polls every `interval`.
//! - Process detection uses the `sysinfo` crate (no subprocess spawning).
//! - Calendar metadata is read from `~/.local/share/gnome-calendar/**/*.ics`
//!   and any extra ICS paths supplied via config.
//! - Results are broadcast on a `tokio::sync::broadcast` channel so the IPC
//!   layer can fan-out to all connected clients.

use std::{
    collections::{HashMap, HashSet},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::Utc;
use icalendar::{CalendarDateTime, Component, DatePerhapsTime};
use sysinfo::{ProcessRefreshKind, RefreshKind, System};
use tracing::{debug, info};

use crate::ipc::{ActiveMeeting, MeetingPlatform, MeetingStatus, ServerMessage};

const MAX_ICS_BYTES: u64 = 1 << 20;

fn read_ics(path: &Path) -> io::Result<String> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_ICS_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ICS_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ICS file exceeds 1 MiB limit",
        ));
    }
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

// ── Platform detection patterns ──────────────────────────────────────────────

struct PlatformPattern {
    platform: MeetingPlatform,
    /// Substrings matched case-insensitively against the process name.
    process_names: &'static [&'static str],
}

const PATTERNS: &[PlatformPattern] = &[
    PlatformPattern {
        platform: MeetingPlatform::Zoom,
        process_names: &["zoom", "zoom.us", "zoomlauncher", "zoom_linux_qt"],
    },
    PlatformPattern {
        platform: MeetingPlatform::Teams,
        process_names: &["teams", "ms-teams", "msteams"],
    },
    PlatformPattern {
        // Google Meet runs inside Chrome; we detect the browser process and
        // rely on calendar enrichment to confirm it is a Meet call.
        platform: MeetingPlatform::Meet,
        process_names: &["chrome", "chromium", "google-chrome"],
    },
    PlatformPattern {
        platform: MeetingPlatform::Slack,
        process_names: &["slack"],
    },
    PlatformPattern {
        platform: MeetingPlatform::Discord,
        process_names: &["discord", "discordcanary", "discordptb"],
    },
    PlatformPattern {
        platform: MeetingPlatform::FaceTime,
        process_names: &["facetime"],
    },
];

// ── ICS calendar helpers ─────────────────────────────────────────────────────

#[derive(Debug, Default)]
struct CalendarEvent {
    uid: String,
    summary: String,
    organizer: String,
    attendees: Vec<String>,
}

/// Return all `.ics` files directly inside `dir` (non-recursive).
fn collect_ics_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    rd.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "ics"))
        .map(|e| e.path())
        .collect()
}

/// Walk well-known calendar directories plus any caller-supplied paths and
/// return every `.ics` file found.
fn find_ics_files(extra_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();

    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        // GNOME Calendar
        let gnome_cal = home.join(".local/share/gnome-calendar");
        if gnome_cal.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&gnome_cal) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        files.extend(collect_ics_files(&p));
                    } else if p.extension().is_some_and(|x| x == "ics") {
                        files.push(p);
                    }
                }
            }
        }

        // Evolution data server
        let evolution = home.join(".local/share/evolution/calendar");
        if evolution.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&evolution) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        files.extend(collect_ics_files(&p));
                    }
                }
            }
        }
    }

    for path in extra_paths {
        if path.is_dir() {
            files.extend(collect_ics_files(path));
        } else if path.is_file() {
            files.push(path.clone());
        }
    }

    files
}

/// Convert a `DatePerhapsTime` to a UTC `DateTime`, best-effort.
fn dpt_to_utc(dpt: DatePerhapsTime) -> Option<chrono::DateTime<Utc>> {
    match dpt {
        DatePerhapsTime::DateTime(CalendarDateTime::Utc(dt)) => Some(dt),
        DatePerhapsTime::DateTime(CalendarDateTime::Floating(ndt)) => Some(ndt.and_utc()),
        DatePerhapsTime::DateTime(CalendarDateTime::WithTimezone { date_time, .. }) => {
            // Best effort: treat floating datetime as UTC when no tz lookup available.
            Some(date_time.and_utc())
        }
        DatePerhapsTime::Date(nd) => nd.and_hms_opt(0, 0, 0).map(|ndt| ndt.and_utc()),
    }
}

/// Parse a single ICS file and return events whose time window contains now.
fn parse_active_events(path: &Path) -> Vec<CalendarEvent> {
    let Ok(content) = read_ics(path) else {
        return vec![];
    };
    let calendar = match content.parse::<icalendar::Calendar>() {
        Ok(c) => c,
        Err(e) => {
            debug!("ICS parse error {:?}: {}", path, e);
            return vec![];
        }
    };

    let now = Utc::now();
    let mut events = Vec::new();

    for component in calendar.components {
        let icalendar::CalendarComponent::Event(ev) = component else {
            continue;
        };

        // Only include events whose window contains now.
        let active = match (ev.get_start(), ev.get_end()) {
            (Some(s), Some(e)) => {
                let s_dt = dpt_to_utc(s);
                let e_dt = dpt_to_utc(e);
                matches!((s_dt, e_dt), (Some(s), Some(e)) if s <= now && now <= e)
            }
            _ => false,
        };
        if !active {
            continue;
        }

        let uid = ev.property_value("UID").unwrap_or_default().to_string();
        let summary = ev.get_summary().unwrap_or_default().to_string();
        let organizer = ev
            .property_value("ORGANIZER")
            .unwrap_or_default()
            .trim_start_matches("mailto:")
            .to_string();
        let attendees: Vec<String> = ev
            .multi_properties()
            .iter()
            .filter(|p| p.key().eq_ignore_ascii_case("ATTENDEE"))
            .map(|p| p.value().trim_start_matches("mailto:").to_string())
            .collect();

        events.push(CalendarEvent {
            uid,
            summary,
            organizer,
            attendees,
        });
    }

    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_ics_is_rejected_before_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calendar.ics");
        std::fs::write(&path, vec![b'x'; MAX_ICS_BYTES as usize + 1]).unwrap();

        let error = read_ics(&path).expect_err("oversized ICS should be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(parse_active_events(&path).is_empty());
    }
}

// ── Detector ─────────────────────────────────────────────────────────────────

/// Configuration for [`MeetingDetector`].
#[derive(Debug, Clone)]
pub struct DetectorConfig {
    /// How often to poll for process changes.
    pub poll_interval: Duration,
    /// Extra ICS file/directory paths to scan for calendar metadata.
    pub extra_ics_paths: Vec<PathBuf>,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(5),
            extra_ics_paths: Vec::new(),
        }
    }
}

pub struct MeetingDetector {
    config: DetectorConfig,
    tx: tokio::sync::broadcast::Sender<ServerMessage>,
    /// Currently tracked meetings keyed by stable bucket ID.
    active: HashMap<String, ActiveMeeting>,
    sys: System,
}

impl MeetingDetector {
    pub fn new(config: DetectorConfig, tx: tokio::sync::broadcast::Sender<ServerMessage>) -> Self {
        Self {
            config,
            tx,
            active: HashMap::new(),
            sys: System::new_with_specifics(
                RefreshKind::new().with_processes(ProcessRefreshKind::new()),
            ),
        }
    }

    /// Spawn the polling loop as a Tokio task and return its handle.
    ///
    /// `force_scan` lets an IPC client trigger an immediate scan. The detector
    /// then publishes a snapshot even when nothing changed, so a newly connected
    /// client always receives current state.
    pub fn spawn(
        mut self,
        force_scan: std::sync::Arc<tokio::sync::Notify>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            info!(
                interval_secs = self.config.poll_interval.as_secs(),
                "Meeting detector started"
            );
            let mut poll_tick = tokio::time::interval(self.config.poll_interval);
            let mut heartbeat_tick = tokio::time::interval(Duration::from_secs(30));
            // Consume the immediate first tick to avoid a double-fire.
            poll_tick.tick().await;

            loop {
                tokio::select! {
                    _ = poll_tick.tick() => self.scan_once(),
                    _ = force_scan.notified() => {
                        self.scan_once();
                        self.broadcast_snapshot();
                    }
                    _ = heartbeat_tick.tick() => {
                        let _ = self.tx.send(ServerMessage::Heartbeat { ts: Utc::now() });
                    }
                }
            }
        })
    }

    /// Run one detection cycle.
    pub fn scan_once(&mut self) {
        self.sys.refresh_processes();

        let detected = self.detect_platforms();
        let detected_ids: HashSet<String> = detected.iter().map(|m| m.id.clone()).collect();
        let active_ids: HashSet<String> = self.active.keys().cloned().collect();

        // New meetings
        for mut meeting in detected {
            if !active_ids.contains(&meeting.id) {
                self.enrich_from_calendar(&mut meeting);
                info!(
                    platform = %meeting.platform,
                    title    = %meeting.title,
                    id       = %meeting.id,
                    "Meeting detected"
                );
                let _ = self.tx.send(ServerMessage::MeetingStarted {
                    meeting: meeting.clone(),
                });
                self.active.insert(meeting.id.clone(), meeting);
                self.broadcast_snapshot();
            }
        }

        // Ended meetings
        for id in active_ids
            .difference(&detected_ids)
            .cloned()
            .collect::<Vec<_>>()
        {
            if let Some(mut meeting) = self.active.remove(&id) {
                meeting.finish();
                info!(
                    platform = %meeting.platform,
                    title    = %meeting.title,
                    id       = %meeting.id,
                    "Meeting ended"
                );
                let _ = self.tx.send(ServerMessage::MeetingEnded {
                    meeting: meeting.clone(),
                });
                self.broadcast_snapshot();
            }
        }
    }

    // ── Internal helpers ─────────────────────────────────────────────────────

    fn detect_platforms(&self) -> Vec<ActiveMeeting> {
        let mut meetings = Vec::new();
        for pattern in PATTERNS {
            if self.process_running(pattern.process_names) {
                // 5-minute time bucket gives a stable ID across polls.
                let bucket = Utc::now().timestamp() / 300;
                let id = format!("{}-{}", pattern.platform, bucket);
                meetings.push(ActiveMeeting::new(id, pattern.platform.clone()));
            }
        }
        meetings
    }

    /// Returns `true` if any running process name contains one of `names`
    /// (case-insensitive substring match).
    fn process_running(&self, names: &[&str]) -> bool {
        self.sys.processes().values().any(|proc| {
            let pname = proc.name().to_lowercase();
            names.iter().any(|n| pname.contains(*n))
        })
    }

    /// Attempt to enrich `meeting` with metadata from local ICS files.
    fn enrich_from_calendar(&self, meeting: &mut ActiveMeeting) {
        let ics_files = find_ics_files(&self.config.extra_ics_paths);
        if ics_files.is_empty() {
            return;
        }
        for path in &ics_files {
            for ev in parse_active_events(path) {
                if ev.summary.is_empty() {
                    continue;
                }
                let summary_lower = ev.summary.to_lowercase();
                let platform_str = meeting.platform.to_string();
                // Match if the event mentions the platform or common call keywords.
                if summary_lower.contains(&platform_str)
                    || summary_lower.contains("call")
                    || summary_lower.contains("meeting")
                    || summary_lower.contains("standup")
                    || summary_lower.contains("sync")
                {
                    meeting.title = ev.summary;
                    meeting.organizer = ev.organizer;
                    meeting.attendees = ev.attendees;
                    meeting.calendar_uid = ev.uid;
                    return;
                }
            }
        }
    }

    fn broadcast_snapshot(&self) {
        let meetings: Vec<ActiveMeeting> = self.active.values().cloned().collect();
        let status = if meetings.iter().any(|m| m.active) {
            MeetingStatus::Active
        } else {
            MeetingStatus::Idle
        };
        let _ = self.tx.send(ServerMessage::Snapshot { status, meetings });
    }
}
