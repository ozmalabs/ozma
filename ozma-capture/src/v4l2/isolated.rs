// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use nix::fcntl::{open, OFlag};
use nix::sys::stat::{major, minor, Mode};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Start = Box<dyn FnOnce() -> Result<Box<dyn CaptureSource>, ApiError> + Send>;

/// One explicitly provisioned Linux video endpoint, for isolated opens only.
///
/// `pin` and `candidates` open cameras immediately. Subsequent provider enumeration
/// and grant checks reuse the pin. The single authorized open consumes that descriptor; after stop, failure
/// or loss, provision a new provider and issue a fresh grant. Register separately
/// from normal discovery. The ID is `isolated:/dev/videoN`.
///
/// This pins a kernel endpoint. Only provision trusted, dedicated cameras: a
/// producer change behind a persistent loopback or switch is not a hotplug.
pub struct IsolatedCameraProvider {
    capability: CaptureCapability,
    incarnation: String,
    identity: Arc<Identity>,
    start: Mutex<Option<Start>>,
}

// Hold both inodes across checks so even reuse of the same minor and name
// cannot make a replacement look like the original registration.
struct Identity {
    paths: [(PathBuf, fs::File); 2],
    retired: AtomicBool,
}

impl Identity {
    fn current(&self) -> bool {
        if self.retired.load(Ordering::Acquire) {
            return false;
        }
        for (path, pinned) in &self.paths {
            if !matches!((fs::symlink_metadata(path), pinned.metadata()),
                (Ok(a), Ok(b)) if same_inode(&a, &b))
            {
                self.retire();
                return false;
            }
        }
        !self.retired.load(Ordering::Acquire)
    }

    fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }
}

fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    (a.dev(), a.ino(), a.rdev()) == (b.dev(), b.ino(), b.rdev())
}

fn lost() -> ApiError {
    ApiError::new(
        codes::CAPTURE_UNAVAILABLE,
        "Isolated camera is unavailable.",
    )
}

impl IsolatedCameraProvider {
    /// Pin up to 32 local cameras in numeric order for review. Each tuple holds
    /// a display label, canonical device path and the corresponding live pin.
    /// Skip inaccessible or unsupported nodes. Drop unselected pins promptly.
    /// This synchronous probe never sets a format, streams or reads frames.
    pub fn candidates() -> Result<Vec<(String, PathBuf, Self)>, ApiError> {
        Self::candidates_in(Path::new("/dev"), |path| Self::pin(path))
    }

    fn candidates_in(
        root: &Path,
        mut pin: impl FnMut(&Path) -> Result<Self, ApiError>,
    ) -> Result<Vec<(String, PathBuf, Self)>, ApiError> {
        let mut indices = Vec::new();
        for entry in fs::read_dir(root).map_err(|e| api_io_error(root, e))? {
            let name = entry.map_err(|e| api_io_error(root, e))?.file_name();
            if let Some(index) = name.to_str().and_then(parse_video_index) {
                if name == format!("video{index}").as_str() {
                    indices.push(index);
                }
            }
        }
        indices.sort_unstable();
        Ok(indices
            .into_iter()
            .filter_map(|index| {
                let path = PathBuf::from(format!("/dev/video{index}"));
                let provider = pin(&path).ok()?;
                // Use the pinned registration's name. Keep the path visible even
                // for long names and exclude control and bidi formatting codes.
                let name: String = provider
                    .capability
                    .name
                    .chars()
                    .take(96)
                    .map(|c| if c.is_ascii_graphic() { c } else { ' ' })
                    .collect();
                let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
                let name = if name.is_empty() { "Camera" } else { &name };
                Some((format!("{name} ({})", path.display()), path, provider))
            })
            .take(32)
            .collect())
    }

    /// Synchronous provisioning. Accept only a literal canonical `/dev/videoN`.
    /// Requires devtmpfs, sysfs and procfs. Does not negotiate or start streaming.
    pub fn pin(path: impl AsRef<Path>) -> Result<Self, ApiError> {
        let path = path.as_ref();
        let index = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(parse_video_index)
            .filter(|i| path.as_os_str() == format!("/dev/video{i}").as_str())
            .ok_or_else(|| ApiError::new(codes::INVALID_REQUEST, "Expected /dev/videoN."))?;
        let inspect = |error| api_io_error(path, error);
        let entry = fs::File::from(
            open(
                path,
                OFlag::O_PATH | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| inspect(e.into()))?,
        );
        let metadata = entry.metadata().map_err(inspect)?;
        if !metadata.file_type().is_char_device() || major(metadata.rdev()) != 81 {
            return Err(lost());
        }
        let sys =
            fs::canonicalize(format!("/sys/class/video4linux/video{index}")).map_err(inspect)?;
        let registration = fs::File::open(&sys).map_err(inspect)?;
        if read_sysfs_name(&sys.join("dev")) != Some(format!("81:{}", minor(metadata.rdev()))) {
            return Err(lost());
        }
        let node = V4l2Node {
            index,
            id: format!("isolated:/dev/video{index}"),
            device_path: path.to_owned(),
            name: read_sysfs_name(&sys.join("name")).unwrap_or_else(|| format!("Camera {index}")),
            capture_like: true,
        };
        // Resolve via the O_PATH handle, never by following a changed /dev path.
        let device = Device::with_path(format!("/proc/self/fd/{}", entry.as_raw_fd()))
            .map_err(|e| worker_io_error(&node, "pin", e))?;
        let opened =
            fs::metadata(format!("/proc/self/fd/{}", device.handle().fd())).map_err(inspect)?;
        if !same_inode(&metadata, &opened) {
            return Err(lost());
        }
        verify_capture(&node, &device)?;
        select_fourcc(&device, &node)?;
        let identity = Identity {
            paths: [(path.to_owned(), entry), (sys, registration)],
            retired: AtomicBool::new(false),
        };
        Self::new(
            node.capability(),
            identity,
            Box::new(move || Ok(Box::new(V4l2Capture::start(node, Some(device))?))),
        )
    }

    fn current(&self) -> bool {
        if self.identity.current() {
            return true;
        }
        // Release an unused device descriptor even if the registry stays alive.
        if let Ok(mut pending) = self.start.lock() {
            pending.take();
        }
        false
    }

    fn new(
        capability: CaptureCapability,
        identity: Identity,
        start: Start,
    ) -> Result<Self, ApiError> {
        let mut nonce = [0u8; 16];
        fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut nonce))
            .map_err(|_| lost())?;
        if !identity.current() {
            return Err(lost());
        }
        Ok(Self {
            capability,
            incarnation: format!("v4l2:{:032x}", u128::from_be_bytes(nonce)),
            identity: Arc::new(identity),
            start: Mutex::new(Some(start)),
        })
    }
}

impl CaptureProvider for IsolatedCameraProvider {
    fn kind(&self) -> CaptureKind {
        CaptureKind::V4l2
    }

    fn enumerate(&self) -> Result<Vec<CaptureCapability>, ApiError> {
        Ok(if self.current() {
            vec![self.capability.clone()]
        } else {
            vec![]
        })
    }

    fn open(&self, capability: &CaptureCapability) -> Result<Box<dyn CaptureSource>, ApiError> {
        if capability.id != self.capability.id {
            return Err(ApiError::new(codes::NOT_FOUND, "Unknown isolated camera."));
        }
        Err(ApiError::new(
            codes::FORBIDDEN,
            "An isolated camera requires an incarnation.",
        ))
    }

    fn isolated_incarnation(&self, id: &str) -> Option<String> {
        (id == self.capability.id && self.current()).then(|| self.incarnation.clone())
    }

    fn open_isolated(
        &self,
        id: &str,
        incarnation: &str,
    ) -> Result<Box<dyn CaptureSource>, ApiError> {
        if self.isolated_incarnation(id).as_deref() != Some(incarnation) {
            return Err(ApiError::new(
                codes::CONFLICT,
                "Camera incarnation mismatch.",
            ));
        }
        let start = self
            .start
            .lock()
            .map_err(|_| lost())?
            .take()
            .ok_or_else(lost)?;
        let inner = start().inspect_err(|_| self.identity.retire())?;
        if !self.identity.current() || inner.id() != id {
            self.identity.retire();
            return Err(lost());
        }
        Ok(Box::new(IsolatedSource {
            inner,
            identity: self.identity.clone(),
        }))
    }
}

struct IsolatedSource {
    inner: Box<dyn CaptureSource>,
    identity: Arc<Identity>,
}

impl Drop for IsolatedSource {
    fn drop(&mut self) {
        self.identity.retire();
    }
}

impl IsolatedSource {
    async fn current(&mut self) -> bool {
        let identity = self.identity.clone();
        tokio::task::spawn_blocking(move || identity.current())
            .await
            .unwrap_or(false)
    }
}

#[async_trait]
impl CaptureSource for IsolatedSource {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn format(&self) -> FrameFormat {
        self.inner.format()
    }

    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        // Check even buffered frames left over from a cancelled read.
        if self.current().await {
            let frame = self.inner.next_frame().await;
            if frame.is_ok() && self.current().await {
                return frame;
            }
            let _ = self.stop().await;
            frame?;
        } else {
            let _ = self.stop().await;
        }
        Err(MediaError::Closed {
            id: self.id().to_owned(),
        })
    }

    async fn stop(&mut self) -> Result<(), MediaError> {
        self.identity.retire();
        self.inner.stop().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeCaptureProvider;
    use crate::provider::CaptureRegistry;

    const ID: &str = "isolated:/dev/video71";

    fn fixture(root: &Path) -> IsolatedCameraProvider {
        let paths = ["video71", "registration"].map(|name| {
            let path = root.join(name);
            fs::write(&path, b"same camera label").unwrap();
            let file = fs::File::open(&path).unwrap();
            (path, file)
        });
        let fake = FakeCaptureProvider::new()
            .with_identity(ID, "Camera")
            .with_frame_limit(1);
        let cap = fake.enumerate().unwrap().remove(0);
        let mut advertised = cap.clone();
        advertised.kind = CaptureKind::V4l2;
        IsolatedCameraProvider::new(
            advertised,
            Identity {
                paths,
                retired: AtomicBool::new(false),
            },
            Box::new(move || fake.open(&cap)),
        )
        .unwrap()
    }

    #[test]
    fn candidates_skip_failed_pins_and_preserve_reviewed_identity() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "video10", "video2", "video0", "video1", "video02", "video", "other",
        ] {
            fs::write(dir.path().join(name), []).unwrap();
        }
        let pins = tempfile::tempdir().unwrap();
        let mut attempts = Vec::new();
        let results = IsolatedCameraProvider::candidates_in(dir.path(), |path| {
            attempts.push(path.to_owned());
            match path.to_str().unwrap() {
                "/dev/video0" | "/dev/video1" => Err(lost()), // rejected capabilities or format
                _ => {
                    let mut provider = fixture(pins.path());
                    provider.capability.id = format!("isolated:{}", path.display());
                    provider.capability.name = if path.ends_with("video2") {
                        "Desk\n\u{202e}Cam\0".into()
                    } else {
                        "X".repeat(4096)
                    };
                    Ok(provider)
                }
            }
        })
        .unwrap();
        assert_eq!(
            attempts,
            [0, 1, 2, 10].map(|i| PathBuf::from(format!("/dev/video{i}")))
        );
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "Desk Cam (/dev/video2)");
        assert_eq!(results[1].0, format!("{} (/dev/video10)", "X".repeat(96)));
        for (_, path, provider) in results {
            assert!(provider
                .isolated_incarnation(&format!("isolated:{}", path.display()))
                .is_some());
            assert!(provider.start.lock().unwrap().is_some());
        }
    }

    #[test]
    fn candidates_stop_after_32_successful_pins() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..40 {
            fs::write(dir.path().join(format!("video{i}")), []).unwrap();
        }
        let mut count = 0;
        let results = IsolatedCameraProvider::candidates_in(dir.path(), |_| {
            count += 1;
            Ok(fixture(dir.path()))
        })
        .unwrap();
        assert_eq!(count, 32);
        assert_eq!(results.len(), 32);
    }

    #[test]
    fn rejects_implicit_and_aliased_paths_before_open() {
        for path in [
            "",
            "auto",
            "video71",
            "/dev/video071",
            "/dev/./video71",
            "/dev/video71/",
        ] {
            assert_eq!(
                IsolatedCameraProvider::pin(path).err().unwrap().code,
                codes::INVALID_REQUEST
            );
        }
    }

    #[tokio::test]
    async fn only_exact_grant_can_consume_pin_once() {
        let dir = tempfile::tempdir().unwrap();
        let provider = fixture(dir.path());
        let token = provider.isolated_incarnation(ID).unwrap();
        assert!(provider.open_isolated("other", &token).is_err());
        assert!(provider.open_isolated(ID, "").is_err());
        assert!(provider.open_isolated(ID, "stale").is_err());
        let registry = CaptureRegistry::new().with(provider);
        assert!(registry.open_id(ID).is_err());
        let mut stream = registry.open_isolated(ID, &token).unwrap();
        assert!(registry.open_isolated(ID, &token).is_err());
        assert_eq!(registry.isolated_incarnation(ID).unwrap(), token);
        stream.next_frame().await.unwrap();
        assert!(stream.next_frame().await.is_err());
        assert!(registry.isolated_incarnation(ID).is_err());
        let next = fixture(dir.path());
        assert_ne!(next.isolated_incarnation(ID).unwrap(), token);
        assert!(next.open_isolated(ID, &token).is_err());
    }

    #[tokio::test]
    async fn loss_of_either_inode_is_terminal_even_after_restoration() {
        for name in ["video71", "registration"] {
            let dir = tempfile::tempdir().unwrap();
            let provider = fixture(dir.path());
            let token = provider.isolated_incarnation(ID).unwrap();
            let mut stream = provider.open_isolated(ID, &token).unwrap();
            let path = dir.path().join(name);
            let original = dir.path().join("original");
            fs::rename(&path, &original).unwrap();
            fs::copy(&original, &path).unwrap();
            assert!(matches!(
                stream.next_frame().await,
                Err(MediaError::Closed { .. })
            ));
            fs::rename(original, path).unwrap();
            assert!(provider.enumerate().unwrap().is_empty());
            assert!(provider.open_isolated(ID, &token).is_err());
            assert!(stream.next_frame().await.is_err());
        }
    }

    #[test]
    fn replacement_before_open_never_starts_capture() {
        let dir = tempfile::tempdir().unwrap();
        let mut provider = fixture(dir.path());
        *provider.start.get_mut().unwrap() = Some(Box::new(|| panic!("opened replacement")));
        let token = provider.isolated_incarnation(ID).unwrap();
        let path = dir.path().join("video71");
        fs::remove_file(&path).unwrap();
        fs::write(path, b"same camera label").unwrap();
        assert!(provider.open_isolated(ID, &token).is_err());
        assert!(provider.start.lock().unwrap().is_none());
        assert!(provider.isolated_incarnation(ID).is_none());
    }

    #[tokio::test]
    async fn stop_and_drop_retire_live_incarnations() {
        let dir = tempfile::tempdir().unwrap();
        for explicit in [true, false] {
            let provider = fixture(dir.path());
            let token = provider.isolated_incarnation(ID).unwrap();
            let mut stream = provider.open_isolated(ID, &token).unwrap();
            if explicit {
                stream.stop().await.unwrap();
                assert!(provider.isolated_incarnation(ID).is_none());
            }
            drop(stream);
            assert!(provider.isolated_incarnation(ID).is_none());
            assert!(provider.open_isolated(ID, &token).is_err());
        }
    }

    #[test]
    fn removal_during_setup_discards_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut provider = fixture(dir.path());
        let token = provider.isolated_incarnation(ID).unwrap();
        let start = provider.start.get_mut().unwrap().take().unwrap();
        let path = dir.path().join("registration");
        *provider.start.get_mut().unwrap() = Some(Box::new(move || {
            fs::remove_file(path).unwrap();
            start()
        }));
        assert!(provider.open_isolated(ID, &token).is_err());
        assert!(provider.isolated_incarnation(ID).is_none());
    }
}
