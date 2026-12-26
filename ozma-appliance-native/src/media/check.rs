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
}
impl Window {
    fn present(&mut self, pixels: &[u32]) -> Result<(), String> {
        assert_eq!(pixels.len(), 1280 * 720);
        assert!(pixels.iter().all(|x| x >> 24 == 255));
        if pixels.iter().any(|x| *x != 0xff000000) {
            self.frames += 1;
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
    };
    for bad in ["https://example.invalid/", "/dev/null", "."] {
        assert!(media::play(bad, &mut w).is_err());
    }
    let paths: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(
        paths.len(),
        3,
        "expected AV, video-only and audio-only fixtures"
    );
    for (index, path) in paths.iter().chain(paths.first()).enumerate() {
        w.frames = 0;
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
            }
        }
    }
}
