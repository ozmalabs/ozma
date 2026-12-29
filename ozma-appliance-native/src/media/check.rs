//! Standalone headless smoke test; see MEDIA.md. No real Window or audio device.
#[path = "../media.rs"]
mod media;
use std::time::Instant;

pub enum Key {
    Back,
    Quit,
}
pub struct Window {
    frames: usize,
    stop: usize,
    centers: Vec<u32>,
}
impl Window {
    fn present(&mut self, pixels: &[u32]) -> Result<(), String> {
        assert_eq!(pixels.len(), 1280 * 720);
        assert!(pixels.iter().all(|x| x >> 24 == 255));
        if pixels.iter().any(|x| *x != 0xff000000) {
            self.frames += 1;
            self.centers.push(pixels[360 * 1280 + 640]);
        }
        Ok(())
    }
    fn poll(&mut self) -> Result<Option<Key>, String> {
        Ok((self.frames >= self.stop).then_some(Key::Back))
    }
}

fn main() {
    assert_eq!(std::env::var("OZMA_MEDIA_AUDIO").as_deref(), Ok("null"));
    let dir = std::env::current_dir().unwrap();
    assert_eq!(
        std::env::var_os("ALSA_CONFIG_PATH").unwrap(),
        dir.join("virtual.conf")
    );
    assert!(!dir.join("samples.raw").exists());
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open("virtual.conf")
        .unwrap();
    std::fs::write(
        "virtual.conf",
        r#"
        pcm.discard { type null }
        pcm.null { type file slave.pcm "discard" file "samples.raw" format "raw" }
    "#,
    )
    .unwrap();
    let mut dst = [0; 2];
    media::rgba_to_argb(&[1, 2, 3, 4, 5, 6, 7, 8], &mut dst).unwrap();
    assert_eq!(dst, [0xff010203, 0xff050607]);
    assert!(media::rgba_to_argb(&[0; 7], &mut dst).is_err());
    let mut w = Window {
        frames: 0,
        stop: usize::MAX,
        centers: Vec::new(),
    };
    for bad in ["https://example.invalid/", "/dev/null", "."] {
        assert!(media::play(bad, &mut w).is_err());
    }
    let paths: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(
        paths.len(),
        5,
        "expected AV, video-only, audio-only, PQ and untagged fixtures"
    );
    for (index, path) in paths[..3].iter().chain(paths.first()).enumerate() {
        w.frames = 0;
        w.centers.clear();
        if index == 3 {
            w.stop = 3;
        }
        let start = Instant::now();
        media::play(path, &mut w).unwrap();
        let elapsed = start.elapsed();
        println!("{path}: {} nonblack frames in {elapsed:?}", w.frames);
        if index == 0 || index == 2 {
            let pcm = std::fs::read("samples.raw").unwrap();
            println!("{} PCM bytes", pcm.len());
            assert!((220000..250000).contains(&pcm.len()));
            assert!(pcm.iter().any(|b| *b != 0));
            std::fs::rename("samples.raw", format!("samples-{index}.raw")).unwrap();
        }
        if index == 3 {
            assert_eq!(w.frames, 3);
        } else {
            assert!(elapsed.as_millis() >= 1000);
            if index == 2 {
                assert_eq!(w.frames, 0);
            } else {
                assert!(w.frames >= 10);
                if index == 0 {
                    check_picture(&paths, &mut w);
                }
            }
        }
    }
}

fn plan(path: &str) -> serde_json::Value {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).unwrap();
    serde_json::json!({"version":1,"content":{"dynamic_range":"sdr","size_bytes":m.len(),
        "mtime_ns":m.mtime()*1_000_000_000+m.mtime_nsec()},
        "output":{"owner":"receiver","effect":"sdr_gain","gain":0.9},
        "timeline":[{"start_s":0.0,"end_s":0.4,"gain":0.6}],"extra":true})
}

fn check_picture(paths: &[String], w: &mut Window) {
    let av = &paths[0];
    let white = w.centers[0];
    assert!(white & 255 >= 240 && w.centers.iter().all(|&p| p == white));
    let scaled = |percent: u32| -> u32 {
        let channel = |shift: u32| (((white >> shift) & 255) * percent + 50u32) / 100u32;
        0xff000000u32 | channel(16) << 16 | channel(8) << 8 | channel(0)
    };
    let mut run = |path: &str, plan: serde_json::Value| {
        std::fs::write("plan.json", plan.to_string()).unwrap();
        media::play_with_picture(path, "plan.json", w)
    };
    for path in &paths[2..] {
        assert!(run(path, plan(path)).is_err());
    }
    for (key, value) in [
        ("/content/size_bytes", "0"),
        ("/content/mtime_ns", "0"),
        ("/content/dynamic_range", "\"hdr\""),
        ("/output/owner", "\"tv\""),
        ("/output/gain", "1.1"),
        ("/timeline/0/gain", "0.59"),
        ("/timeline/0/end_s", "0"),
    ] {
        let mut bad = plan(av);
        *bad.pointer_mut(key).unwrap() = serde_json::from_str(value).unwrap();
        assert!(run(av, bad).is_err(), "accepted {key}");
    }
    assert!(!std::path::Path::new("samples.raw").exists());
    let plain = w.centers.len();
    std::fs::write("plan.json", plan(av).to_string()).unwrap();
    media::play_with_picture(av, "plan.json", w).unwrap();
    let adjusted = &w.centers[plain..];
    assert!(adjusted.contains(&scaled(60)));
    assert!(adjusted.iter().any(|&p| p > scaled(60) && p < scaled(90)));
    assert_eq!(adjusted.last(), Some(&scaled(90)));
    assert!(adjusted.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(std::fs::read("samples.raw").unwrap() == std::fs::read("samples-0.raw").unwrap());
    std::fs::rename("samples.raw", "samples-picture.raw").unwrap();
    println!("{} adjusted frames, unchanged PCM", adjusted.len());
}
