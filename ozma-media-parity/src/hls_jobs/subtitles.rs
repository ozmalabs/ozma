// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Fixed synthetic presentation. Only the fixture generator can supply input bytes.
use super::{digest, private_dir, workspace, Grant, Tree, NEXT};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub const MAX_BUNDLE: usize = 64 * 1024;
const PLAYLIST: &[u8] = b"#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:4.000,\ncaptions.vtt\n#EXT-X-ENDLIST\n";

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Io,
    Timeout,
    Invalid,
    Missing,
    Unsupported,
    Denied,
    TooLarge,
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Track {
    pub index: u32,
    pub language: String,
    pub codec: String,
    pub kind: String,
}

#[derive(Deserialize)]
pub struct Reference {
    #[serde(flatten)]
    pub track: Track,
    pub vtt: Option<String>,
    pub playlist: Option<String>,
}

#[derive(Deserialize)]
pub struct Selection {
    pub index: Option<u32>,
    pub language: Option<String>,
    pub selected: Option<u32>,
}

#[derive(Deserialize)]
pub struct Oracle {
    pub tracks: Vec<Reference>,
    pub selections: Vec<Selection>,
}

#[derive(Deserialize)]
struct Capture {
    source: String,
    #[serde(flatten)]
    oracle: Oracle,
}

#[derive(Deserialize)]
struct Probe {
    streams: Vec<Stream>,
}
#[derive(Deserialize)]
struct Stream {
    index: u32,
    codec_name: String,
    tags: Tags,
}
#[derive(Deserialize)]
struct Tags {
    language: String,
}

fn command(program: &str, root: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root)
        .env("TMPDIR", root)
        .current_dir(root)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    cmd
}

// Limit the pipe itself. An oversized conversion never becomes a disk asset.
async fn bounded(cmd: &mut Command, limit: usize, seconds: u64) -> Result<Vec<u8>> {
    let mut child = cmd.spawn()?;
    let mut stdout = child.stdout.take().ok_or(Error::Io)?.take(limit as u64 + 1);
    let result = tokio::time::timeout(Duration::from_secs(seconds), async {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).await?;
        if bytes.len() > limit {
            return Err(Error::TooLarge);
        }
        if !child.wait().await?.success() {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    })
    .await
    .unwrap_or(Err(Error::Timeout));
    if result.is_err() {
        let _ = child.kill().await;
    }
    result
}

fn write(path: PathBuf, bytes: &[u8]) -> Result<()> {
    File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}

pub struct Fixture {
    root: Tree,
    source_hash: [u8; 32],
    tracks: Vec<Track>,
}

impl Fixture {
    /// Return the Python observations separately; selection uses only Rust's probe.
    pub async fn synthetic() -> Result<(Self, Oracle)> {
        let root = workspace().map_err(|_| Error::Io)?;
        let generator = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/hls_subtitles_fixture.py"
        );
        let raw = bounded(
            command("python3", &root.0).args(["-IB", generator]),
            2 << 20,
            90,
        )
        .await?;
        let capture: Capture = serde_json::from_slice(&raw).map_err(|_| Error::Invalid)?;
        let source = STANDARD
            .decode(capture.source)
            .map_err(|_| Error::Invalid)?;
        if source.is_empty() || source.len() > 1 << 20 {
            return Err(Error::Invalid);
        }
        write(root.0.join("source.mkv"), &source)?;
        let source_hash = Sha256::digest(&source).into();
        let raw = bounded(
            command("ffprobe", &root.0).args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-f",
                "matroska",
                "-select_streams",
                "s",
                "-show_entries",
                "stream=index,codec_name:stream_tags=language",
                "-of",
                "json",
                "source.mkv",
            ]),
            65536,
            12,
        )
        .await?;
        let probe: Probe = serde_json::from_slice(&raw).map_err(|_| Error::Invalid)?;
        let tracks = probe
            .streams
            .into_iter()
            .map(|stream| {
                let kind = match stream.codec_name.as_str() {
                    "subrip" | "ass" => "text",
                    "dvd_subtitle" | "dvb_subtitle" | "hdmv_pgs_subtitle" | "xsub" => "image",
                    _ => "unknown",
                };
                Track {
                    index: stream.index,
                    codec: stream.codec_name,
                    language: stream.tags.language,
                    kind: kind.into(),
                }
            })
            .collect();
        Ok((
            Self {
                root,
                source_hash,
                tracks,
            },
            capture.oracle,
        ))
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }
    pub fn directory(&self) -> &Path {
        &self.root.0
    }

    /// An explicit absolute index and language must agree. No implicit fallback.
    pub fn select(&self, index: Option<u32>, language: Option<&str>) -> Result<&Track> {
        if index.is_none() && language.is_none() {
            return Err(Error::Missing);
        }
        let mut matches = self.tracks.iter().filter(|track| {
            index.is_none_or(|i| i == track.index) && language.is_none_or(|l| l == track.language)
        });
        let track = matches.next().ok_or(Error::Missing)?;
        if matches.next().is_some() {
            return Err(Error::Invalid);
        }
        if track.kind != "text" {
            return Err(Error::Unsupported);
        }
        Ok(track)
    }

    fn check_source(&self) -> Result<()> {
        if digest(&self.directory().join("source.mkv")).map_err(|_| Error::Invalid)?
            != self.source_hash
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub async fn prepare(
        &self,
        grant: &Grant,
        index: Option<u32>,
        language: Option<&str>,
        budget: usize,
    ) -> Result<Pending<'_>> {
        if !grant.active() {
            return Err(Error::Denied);
        }
        let track = self.select(index, language)?;
        if !(PLAYLIST.len() + 1..=MAX_BUNDLE).contains(&budget) {
            return Err(Error::TooLarge);
        }
        self.check_source()?;
        let dest = self.directory().join(format!(
            "subtitles-{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let stage = dest.with_extension("building");
        private_dir(&stage)?;
        let stage = Tree(stage, true);
        let vtt = bounded(
            command("ffmpeg", self.directory()).args([
                "-nostdin",
                "-v",
                "error",
                "-xerror",
                "-protocol_whitelist",
                "file,pipe",
                "-f",
                "matroska",
                "-i",
                "source.mkv",
                "-map",
                &format!("0:{}", track.index),
                "-c:s",
                "webvtt",
                "-f",
                "webvtt",
                "pipe:1",
            ]),
            budget - PLAYLIST.len(),
            12,
        )
        .await?;
        self.check_source()?;
        if !grant.active() {
            return Err(Error::Denied);
        }
        let text = std::str::from_utf8(&vtt).map_err(|_| Error::Invalid)?;
        if !text.starts_with("WEBVTT\n\n") || text.matches(" --> ").count() != 2 {
            return Err(Error::Invalid);
        }
        write(stage.0.join("captions.vtt"), &vtt)?;
        write(stage.0.join("index.m3u8"), PLAYLIST)?;
        Ok(Pending {
            fixture: self,
            stage,
            dest,
            grant: grant.clone(),
            track,
            hash: Sha256::digest(vtt).into(),
        })
    }
}

pub struct Pending<'a> {
    fixture: &'a Fixture,
    stage: Tree,
    dest: PathBuf,
    grant: Grant,
    track: &'a Track,
    hash: [u8; 32],
}

impl<'a> Pending<'a> {
    pub fn publish(self) -> Result<Bundle> {
        self.fixture.check_source()?;
        let current = self.grant.current.lock().unwrap();
        if *current != Some(self.grant.revision) || !self.grant.unexpired() {
            return Err(Error::Denied);
        }
        fs::rename(&self.stage.0, &self.dest)?;
        drop(current);
        Ok(Bundle {
            track: self.track.clone(),
            root: Tree(self.dest, true),
            grant: self.grant,
            hash: self.hash,
        })
    }
}

pub struct Bundle {
    pub track: Track,
    root: Tree,
    grant: Grant,
    hash: [u8; 32],
}

/// Project the fixed single-variant FFmpeg master without changing the sealed
/// package. Only known renditions and session-relative locations are emitted.
pub fn captioned_master(raw: &[u8], captions: &[Bundle], grant: &Grant) -> Result<Vec<u8>> {
    if !grant.active() {
        return Err(Error::Denied);
    }
    if raw.len() > MAX_BUNDLE {
        return Err(Error::TooLarge);
    }
    let text = std::str::from_utf8(raw).map_err(|_| Error::Invalid)?;
    let mut lines = text.lines().filter(|line| !line.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err(Error::Invalid);
    }
    let version = lines
        .next()
        .filter(|line| matches!(*line, "#EXT-X-VERSION:3" | "#EXT-X-VERSION:6"))
        .ok_or(Error::Invalid)?;
    let variant = lines
        .next()
        .filter(|line| {
            line.starts_with("#EXT-X-STREAM-INF:BANDWIDTH=")
                && !line.contains("SUBTITLES=")
                && !line.contains("URI=")
                && !line.contains(char::is_control)
        })
        .ok_or(Error::Invalid)?;
    if lines.next() != Some("720p/index.m3u8") || lines.next().is_some() || captions.len() != 2 {
        return Err(Error::Invalid);
    }
    let mut master = format!("#EXTM3U\n{version}\n");
    for (tag, language, name, default) in [
        ("eng", "en", "English", "YES"),
        ("fra", "fr", "French", "NO"),
    ] {
        let bundle = captions
            .iter()
            .find(|b| b.track.language == tag)
            .ok_or(Error::Missing)?;
        if bundle.grant.id != grant.id || bundle.grant.revision != grant.revision {
            return Err(Error::Denied);
        }
        bundle.read("index.m3u8")?;
        bundle.read("captions.vtt")?;
        master.push_str(&format!(
            concat!(
                "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{}\",LANGUAGE=\"{}\",",
                "DEFAULT={},AUTOSELECT=YES,FORCED=NO,URI=\"subtitles/{}/index.m3u8\"\n"
            ),
            name, language, default, tag
        ));
    }
    master.push_str(&format!("{variant},SUBTITLES=\"subs\"\n720p/index.m3u8\n"));
    if master.len() > MAX_BUNDLE {
        return Err(Error::TooLarge);
    }
    if !grant.active() {
        return Err(Error::Denied);
    }
    Ok(master.into_bytes())
}

impl Bundle {
    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        if !self.grant.active() {
            return Err(Error::Denied);
        }
        if !matches!(name, "index.m3u8" | "captions.vtt") {
            return Err(Error::Invalid);
        }
        let dir = self.root.0.symlink_metadata()?;
        if !dir.is_dir() || dir.mode() & 0o077 != 0 {
            return Err(Error::Invalid);
        }
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.0.join(name))?;
        let info = file.metadata()?;
        if !info.is_file() || info.nlink() != 1 || info.mode() & 0o077 != 0 {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::new();
        file.take(MAX_BUNDLE as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BUNDLE {
            return Err(Error::TooLarge);
        }
        if (name == "index.m3u8" && bytes != PLAYLIST)
            || (name == "captions.vtt" && <[u8; 32]>::from(Sha256::digest(&bytes)) != self.hash)
        {
            return Err(Error::Invalid);
        }
        if !self.grant.active() {
            return Err(Error::Denied);
        }
        Ok(bytes)
    }
}
