// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local playback. See MEDIA.md for the runtime requirements and trust boundary.
use crate::{Key, Window};
use std::{
    fs::File,
    io::{self, Read, Seek},
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread,
    time::Duration,
};

#[path = "media/picture.rs"]
pub(crate) mod picture;

const PIXELS: usize = 1280 * 720;

/// Convert a packed `ozma_decode::DecodedVideoFrame::to_rgba()` image to
/// opaque native Display pixels. The caller supplies width * height pixels.
pub fn rgba_to_argb(bytes: &[u8], pixels: &mut [u32]) -> Result<(), String> {
    if pixels.is_empty() || pixels.len().checked_mul(4) != Some(bytes.len()) {
        return Err("RGBA frame length does not match destination".into());
    }
    for (p, c) in pixels.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *p = u32::from_be_bytes([255, c[0], c[1], c[2]]);
    }
    Ok(())
}

// Restrict both tools to the same already-open regular file, including when
// probing a container with references. fd: supports seeking (e.g. MP4 moov).
fn input(tool: &str, file: &File) -> Result<Command, String> {
    let mut cmd = Command::new(tool);
    cmd.stdin(file.try_clone().map_err(|e| e.to_string())?)
        .stdout(Stdio::piped())
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "fd",
            "-format_whitelist",
            "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,ogg,wav,flac,mp3,aac,mpeg,mpegts",
        ]);
    Ok(cmd)
}

struct Player(Child);
impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Keep window events on the UI thread even while the helper is blocked on
// input or audio. Drop the child before joining its stdout reader on all exits.
fn run<T: Send>(
    cmd: &mut Command,
    read: impl FnOnce(std::process::ChildStdout) -> Result<T, String> + Send,
    mut tick: impl FnMut() -> Result<bool, String>,
) -> Result<Option<T>, String> {
    let tool = cmd.get_program().to_string_lossy();
    let name = tool.into_owned();
    thread::scope(|scope| {
        let mut child = Player(
            cmd.spawn()
                .map_err(|e| format!("{name} unavailable: {e}"))?,
        );
        let stdout = child.0.stdout.take().unwrap();
        let reader = thread::Builder::new()
            .spawn_scoped(scope, move || read(stdout))
            .map_err(|e| format!("media reader unavailable: {e}"))?;
        loop {
            if !tick()? {
                return Ok(None);
            }
            if let Some(status) = child.0.try_wait().map_err(|e| e.to_string())? {
                if !status.success() {
                    return Err(format!(
                        "{name} failed ({status}); check file, codec, fd: support and audio sink"
                    ));
                }
                return reader.join().map_err(|_| "media reader failed")?.map(Some);
            }
            thread::sleep(Duration::from_millis(5));
        }
    })
}

fn active(window: &mut Window) -> Result<bool, String> {
    Ok(!matches!(window.poll()?, Some(Key::Back | Key::Quit)))
}

pub fn play(path: &str, window: &mut Window) -> Result<(), String> {
    play_local(path, None, window)
}

pub fn play_with_picture(path: &str, plan_path: &str, window: &mut Window) -> Result<(), String> {
    play_local(path, Some(plan_path), window)
}

fn play_local(path: &str, plan_path: Option<&str>, window: &mut Window) -> Result<(), String> {
    if path.contains("://") || !std::path::Path::new(path).is_file() {
        return Err("media requires a local regular file".into());
    }
    let mut file = File::open(path).map_err(|e| format!("open media: {e}"))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("media requires a regular file".into());
    }
    let mut picture = if let Some(plan) = plan_path {
        let Some(effect) = picture::load(plan, &file, window)? else {
            return Ok(());
        };
        file.rewind().map_err(|e| e.to_string())?;
        Some(effect)
    } else {
        None
    };
    let mut probe = input("ffprobe", &file)?;
    probe.args([
        "-show_entries",
        "stream=codec_type:stream_disposition=attached_pic",
        "-of",
        "csv=p=0",
        "fd:",
    ]);
    let Some(streams) = run(
        &mut probe,
        |out| {
            let mut text = String::new();
            out.take(65536)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            Ok(text)
        },
        || active(window),
    )?
    else {
        return Ok(());
    };
    let audio = streams.lines().any(|s| s.starts_with("audio,"));
    let video = streams.lines().any(|s| s.starts_with("video,0"));
    if !audio && !video {
        return Err("no playable audio or video stream".into());
    }
    file.rewind().map_err(|e| e.to_string())?;
    let mut cmd = input("ffmpeg", &file)?;
    cmd.args([
        "-nostdin",
        "-xerror",
        "-re",
        "-readrate_initial_burst",
        "0.01",
        "-threads",
        "1",
        "-i",
        "fd:",
    ]);
    if audio {
        cmd.args([
            "-map",
            "0:a:0",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-c:a",
            "pcm_s16le",
        ]);
        match std::env::var("OZMA_MEDIA_AUDIO").as_deref() {
            Ok("null") => cmd.args(["-f", "alsa", "null"]),
            Ok("pulse") => cmd.args(["-f", "pulse", "-buffer_duration", "50", "Ozma"]),
            Ok("alsa") | Err(std::env::VarError::NotPresent) => cmd.args(["-f", "alsa", "default"]),
            _ => return Err("OZMA_MEDIA_AUDIO must be alsa, pulse or null".into()),
        };
    }
    let pq = picture.as_ref().is_some_and(|p| p.pq);
    if video {
        let mut filters = String::from("fps=30:start_time=0,scale=w='if(gt(dar,16/9),1280,max(1,720*dar))':h='if(gt(dar,16/9),max(1,1280/dar),720)',setsar=1,pad=1280:720:(ow-iw)/2:(oh-ih)/2");
        if pq {
            filters.push_str(",format=yuv420p10le,zscale=matrixin=2020_ncl:rangein=limited:range=full,format=gbrp10le");
        }
        let format = if pq { "gbrp10le" } else { "rgba" };
        cmd.args([
            "-map", "0:V:0", "-vf", &filters, "-threads", "1", "-pix_fmt", format, "-f",
            "rawvideo", "pipe:1",
        ]);
    }
    let mut pixels = vec![0xff000000; PIXELS];
    window.present(&pixels)?;
    let latest = Mutex::new(None::<(Vec<u8>, Option<f64>)>);
    let mut present = |window: &mut Window| -> Result<(), String> {
        let frame = latest.lock().unwrap().take();
        if let Some((bytes, gain)) = frame {
            if pq {
                #[cfg(feature = "vidaa")]
                if window.present_pq(&bytes)? {
                    return Ok(());
                }
                picture::preview(&bytes, &mut pixels);
            } else if let Some(gain) = gain {
                picture::convert(&bytes, &mut pixels, gain);
            } else {
                rgba_to_argb(&bytes, &mut pixels)?;
            }
            window.present(&pixels)?;
        }
        Ok(())
    };
    let result = run(
        &mut cmd,
        |mut out| {
            if !video {
                return Ok(());
            }
            let mut frame = 0u64;
            loop {
                let mut bytes = vec![0; PIXELS * if pq { 6 } else { 4 }];
                match out.read_exact(&mut bytes[..1]) {
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && frame > 0 => {
                        return Ok(())
                    }
                    Err(e) => return Err(format!("missing video: {e}")),
                    Ok(()) => (),
                }
                out.read_exact(&mut bytes[1..])
                    .map_err(|e| format!("short video frame: {e}"))?;
                // Never block audio on a slow display: replace stale frames.
                let gain = picture.as_mut().map(|p| p.advance(frame));
                *latest.lock().unwrap() = Some((bytes, gain));
                frame += 1;
            }
        },
        || {
            present(window)?;
            active(window)
        },
    )?;
    if result.is_some() {
        present(window)?;
    }
    Ok(())
}
