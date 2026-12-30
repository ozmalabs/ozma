// SPDX-License-Identifier: AGPL-3.0-only
//! Opt-in local X11 capture. Requires `/usr/bin/python3`, python3-xlib and an
//! already composited, viewable TrueColor window. The selection is the window
//! surface (including content drawn by its children), not a process boundary.
//! Trust the local X server, compositor and producer. No desktop readback.

use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_media::{CaptureSource, Frame, FrameFormat, MediaError, PixelFormat};
use ozma_protocol::{codes, ApiError, CaptureCapability, CaptureKind};

use crate::provider::{monotonic_pts, next_sequence, CaptureProvider};

// A single helper owns one X connection from selection through the last read.
// Never initiate redirection on a live window: the server can seed undefined
// backing pixels from overlapping windows. Name only existing backing storage.
// Never retry NameWindowPixmap, even after a transient unmap or an XID reuse.
const HELPER: &str = r#"
import sys, struct
out = sys.stdout.buffer
sys.stdout = sys.stderr
from Xlib import display, X, Xatom, error
from Xlib.ext import composite

def require(ok):
    if not ok:
        raise SystemExit(1)

d = display.Display(sys.argv[1])
errors = []
d.set_error_handler(lambda error, request: errors.append(error))
v = d.composite_query_version()
require((v.major_version, v.minor_version) >= (0, 2))
info = d.display.info
require(info.image_byte_order == X.LSBFirst and any(
    f.depth == 24 and f.bits_per_pixel == 32 for f in info.pixmap_formats))
root = d.screen().root

def clients():
    for name in ('_NET_CLIENT_LIST_STACKING', '_NET_CLIENT_LIST'):
        prop = root.get_property(d.intern_atom(name), Xatom.WINDOW, 0, 4096)
        if prop and prop.format == 32 and prop.property_type == Xatom.WINDOW:
            return prop.value
    return [child.id for child in root.query_tree().children]

if sys.argv[2] == 'list' or len(sys.argv) > 3:
    window_type = d.intern_atom('_NET_WM_WINDOW_TYPE')
    excluded = {d.intern_atom('_NET_WM_WINDOW_TYPE_' + kind) for kind in
                ('DESKTOP', 'DOCK', 'TOOLTIP', 'NOTIFICATION', 'DND', 'POPUP_MENU', 'DROPDOWN_MENU')}

def suitable(window, a):
    if a.win_class != X.InputOutput or a.map_state != X.IsViewable or a.override_redirect:
        return False
    prop = window.get_property(window_type, Xatom.ATOM, 0, 32)
    return not (prop and prop.format == 32 and excluded.intersection(prop.value))

if sys.argv[2] == 'list':
    ids = []
    for xid in reversed(list(dict.fromkeys(clients()))[-4096:]):
        if not xid or xid == root.id:
            continue
        try:
            window = d.create_resource_object('window', xid)
            if suitable(window, window.get_attributes()):
                ids.append(xid)
                if len(ids) == 64:
                    break
        except error.XError:
            continue # disappeared during discovery
    out.write(struct.pack('>B%dI' % len(ids), len(ids), *ids))
    out.flush()
    raise SystemExit(0)

w = d.create_resource_object('window', int(sys.argv[2]))
require(all(w.id != screen.root.id for screen in info.roots))

# Subscription is the selection point. All subsequent replies are ordered
# after it on this connection. A round trip drains prior lifecycle events.
w.change_attributes(event_mask=X.StructureNotifyMask)
a = w.get_attributes()
if len(sys.argv) > 3:
    require(suitable(w, a) and w.id in clients())
g = w.get_geometry()
width, height, border = g.width, g.height, g.border_width
require(g.root.id == d.screen().root.id and g.depth == 24 and
        a.win_class == X.InputOutput and a.map_state == X.IsViewable and
        0 < width * height <= 4096 * 2160)
require(any(vis.visual_id == a.visual and vis.visual_class == X.TrueColor and
            (vis.red_mask, vis.green_mask, vis.blue_mask) == (0xff0000, 0xff00, 0xff)
            for dep in d.screen().allowed_depths for vis in dep.visuals))
p = w.composite_name_window_pixmap()

def check():
    require(w.get_attributes().map_state == X.IsViewable)
    require(not errors)
    while d.pending_events():
        e = d.next_event()
        if e.type in (X.DestroyNotify, X.UnmapNotify, X.MapNotify, X.ReparentNotify,
                      X.ConfigureNotify, X.GravityNotify):
            raise SystemExit(1)

check()
out.write(struct.pack('>HH', width, height))
out.flush()
while True:
    cmd = sys.stdin.buffer.read(1)
    require(cmd in (b'?', b'F', b'T'))
    check()
    if cmd == b'?':
        out.write(b'Y')
    elif cmd == b'T':
        title = b''
        for name, kind, encoding in (('_NET_WM_NAME', d.intern_atom('UTF8_STRING'), 'utf8'),
                                     ('WM_NAME', Xatom.STRING, 'latin1')):
            prop = w.get_property(d.intern_atom(name), kind, 0, 128)
            if prop and prop.format == 8 and prop.value:
                title = prop.value.decode(encoding, 'replace').encode('utf8')
                break
        check()
        out.write(struct.pack('>H', len(title)) + title)
    else:
        image = p.get_image(border, border, width, height, X.ZPixmap, 0xffffff)
        require(image.depth == 24 and len(image.data) == width * height * 4)
        rgb = bytearray(width * height * 3)
        for i in range(3):
            rgb[i::3] = image.data[2-i::4]
        check()
        out.write(rgb)
    out.flush()
"#;

struct Helper {
    child: Child,
    socket: UnixStream,
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Helper {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        let (socket, peer) = UnixStream::pair()?;
        let timeout = Some(Duration::from_secs(5));
        socket.set_read_timeout(timeout)?;
        socket.set_write_timeout(timeout)?;
        let child = command
            .stdin(OwnedFd::from(peer.try_clone()?))
            .stdout(OwnedFd::from(peer))
            .stderr(Stdio::null())
            .spawn()?;
        // Release Command's copies of the peer so EOF is observable.
        command.stdin(Stdio::null()).stdout(Stdio::null());
        Ok(Self { child, socket })
    }

    fn start(command: &mut Command) -> io::Result<(Self, FrameFormat)> {
        let mut helper = Self::spawn(command)?;
        let mut header = [0; 4];
        helper.socket.read_exact(&mut header)?;
        let [a, b, c, d] = header;
        let width = u16::from_be_bytes([a, b]) as u32;
        let height = u16::from_be_bytes([c, d]) as u32;
        if !(1..=4096 * 2160).contains(&(width * height)) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((helper, FrameFormat::rgb24(width, height)))
    }

    fn check(&mut self) -> io::Result<()> {
        self.socket.write_all(b"?")?;
        let mut ack = [0];
        self.socket.read_exact(&mut ack)?;
        if &ack != b"Y" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

struct Pin(Mutex<Option<Helper>>);

impl Pin {
    // A failed exchange is terminal: even a short read loses framing.
    fn exchange<T>(&self, op: impl FnOnce(&mut Helper) -> io::Result<T>) -> Option<T> {
        let mut guard = self.0.lock().ok()?;
        let mut helper = guard.take()?;
        let result = op(&mut helper).ok()?;
        *guard = Some(helper);
        Some(result)
    }

    fn live(&self) -> bool {
        self.exchange(Helper::check).is_some()
    }
}

/// One explicit selection. Register with `CaptureRegistry::with` and use only
/// its isolated APIs. Construct a new provider for each fresh selection.
pub struct IsolatedWindowProvider {
    id: String,
    incarnation: String,
    format: FrameFormat,
    pin: Arc<Pin>,
}

impl IsolatedWindowProvider {
    /// Synchronously review up to 64 viewable top-level windows on local `:N`.
    /// Each label is untrusted metadata from the pinned window. Keep the chosen
    /// `selected-window` provider, drop the others, and never reselect by XID.
    /// Each pin owns a helper process and X connection. No pixels are read.
    pub fn candidates(display: &str) -> Result<Vec<(String, Self)>, ApiError> {
        Self::discover(display, || Command::new("/usr/bin/python3"))
    }

    fn discover(
        display: &str,
        command: impl Fn() -> Command,
    ) -> Result<Vec<(String, Self)>, ApiError> {
        if !Self::local(display) {
            return Err(ApiError::new(
                codes::INVALID_REQUEST,
                "Specify a local :N display.",
            ));
        }
        let list = || -> io::Result<Vec<u32>> {
            let mut helper = Helper::spawn(
                command()
                    .env_remove("DISPLAY")
                    .args(["-I", "-B", "-c", HELPER, display, "list"]),
            )?;
            let mut count = [0];
            helper.socket.read_exact(&mut count)?;
            (0..count[0].min(64))
                .map(|_| {
                    let mut xid = [0; 4];
                    helper.socket.read_exact(&mut xid)?;
                    Ok(u32::from_be_bytes(xid))
                })
                .collect()
        };
        let mut result = Vec::new();
        for xid in list().map_err(|_| {
            ApiError::new(
                codes::UNSUPPORTED,
                "Cannot list local X11 windows. Requires python3-xlib and XComposite.",
            )
        })? {
            let provider = match Self::bind("selected-window", display, xid, command(), true) {
                Ok(p) => p,
                Err(e) if e.code == codes::UNSUPPORTED => continue,
                Err(e) => return Err(e),
            };
            let Some(bytes) = provider.pin.exchange(|helper| {
                helper.socket.write_all(b"T")?;
                let mut len = [0; 2];
                helper.socket.read_exact(&mut len)?;
                let mut bytes = vec![0; u16::from_be_bytes(len) as usize];
                helper.socket.read_exact(&mut bytes)?;
                Ok(bytes)
            }) else {
                continue;
            };
            let title: String = String::from_utf8_lossy(&bytes)
                .chars()
                .filter(|c| {
                    !c.is_control()
                        && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                })
                .take(96)
                .collect();
            let title = if title.trim().is_empty() {
                "Untitled"
            } else {
                title.trim()
            };
            result.push((format!("{title} (0x{xid:08x})"), provider));
        }
        result.retain(|(_, p)| p.pin.live());
        Ok(result)
    }

    fn local(display: &str) -> bool {
        display
            .strip_prefix(':')
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<u16>().is_ok())
    }

    /// Bind the window currently at `xid` on local display `:N` (screen 0).
    /// Obtain consent against the returned selection, never a cached XID.
    /// Selection and discovery perform synchronous server round trips.
    pub fn select(id: &str, display: &str, xid: u32) -> Result<Self, ApiError> {
        Self::bind(id, display, xid, Command::new("/usr/bin/python3"), false)
    }

    fn bind(
        id: &str,
        display: &str,
        xid: u32,
        mut command: Command,
        candidate: bool,
    ) -> Result<Self, ApiError> {
        if id.trim().is_empty() || xid == 0 || !Self::local(display) {
            return Err(ApiError::new(
                codes::INVALID_REQUEST,
                "Specify a source ID, local :N display and nonzero window XID.",
            ));
        }
        let incarnation = std::fs::read_to_string("/proc/sys/kernel/random/uuid")
            .map_err(|_| ApiError::new(codes::INTERNAL, "Cannot allocate selection identity."))?;
        command
            .env_remove("DISPLAY")
            .args(["-I", "-B", "-c", HELPER, display])
            .arg(xid.to_string());
        if candidate {
            command.arg("candidate");
        }
        let (helper, format) = Helper::start(&mut command).map_err(|_| ApiError::new(
            codes::UNSUPPORTED, "Cannot pin X11 window. Requires python3-xlib and a viewable, composited 24-bit TrueColor window."))?;
        Ok(Self {
            id: id.into(),
            incarnation: incarnation.trim().into(),
            format,
            pin: Arc::new(Pin(Mutex::new(Some(helper)))),
        })
    }
}

const FPS: u32 = 30;

impl CaptureProvider for IsolatedWindowProvider {
    fn kind(&self) -> CaptureKind {
        CaptureKind::X11
    }

    fn enumerate(&self) -> Result<Vec<CaptureCapability>, ApiError> {
        if !self.pin.live() {
            return Ok(Vec::new());
        }
        Ok(vec![CaptureCapability {
            id: self.id.clone(),
            name: "Selected X11 window".into(),
            kind: self.kind(),
            formats: vec![PixelFormat::Rgb24.as_str().into()],
            max_width: self.format.width,
            max_height: self.format.height,
            max_fps: FPS,
            compressed: false,
            hdr: false,
            has_audio: false,
        }])
    }

    fn open(&self, _: &CaptureCapability) -> Result<Box<dyn CaptureSource>, ApiError> {
        Err(ApiError::new(
            codes::UNSUPPORTED,
            "Window capture requires an explicit incarnation.",
        ))
    }

    fn isolated_incarnation(&self, id: &str) -> Option<String> {
        (id == self.id && self.pin.live()).then(|| self.incarnation.clone())
    }

    fn open_isolated(
        &self,
        id: &str,
        incarnation: &str,
    ) -> Result<Box<dyn CaptureSource>, ApiError> {
        if id != self.id || incarnation != self.incarnation || !self.pin.live() {
            return Err(ApiError::new(
                codes::CONFLICT,
                "Window selection unavailable or changed.",
            ));
        }
        let now = Instant::now();
        Ok(Box::new(WindowSource {
            id: self.id.clone(),
            format: self.format,
            pin: Some(self.pin.clone()),
            origin: now,
            deadline: now,
            sequence: None,
            pts: None,
        }))
    }
}

struct WindowSource {
    id: String,
    format: FrameFormat,
    pin: Option<Arc<Pin>>,
    origin: Instant,
    deadline: Instant,
    sequence: Option<u64>,
    pts: Option<u64>,
}

#[async_trait]
impl CaptureSource for WindowSource {
    fn id(&self) -> &str {
        &self.id
    }
    fn format(&self) -> FrameFormat {
        self.format
    }

    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        let pin = self.pin.clone().ok_or(MediaError::EndOfStream)?;
        tokio::time::sleep_until(self.deadline.into()).await;
        self.deadline = Instant::now() + Duration::from_secs_f64(1.0 / FPS as f64);
        let len = (self.format.width * self.format.height * 3) as usize;
        let result = tokio::task::spawn_blocking(move || {
            pin.exchange(|helper| {
                let mut data = vec![0; len];
                helper.socket.write_all(b"F")?;
                helper.socket.read_exact(&mut data)?;
                // Recheck after the transfer, before releasing any bytes.
                helper.check()?;
                Ok(data)
            })
        })
        .await;
        let Ok(Some(data)) = result else {
            self.pin = None;
            return Err(MediaError::EndOfStream);
        };
        let pts = monotonic_pts(self.origin.elapsed().as_micros() as u64, self.pts);
        let sequence = next_sequence(self.sequence);
        self.pts = Some(pts);
        self.sequence = Some(sequence);
        Frame::with_data(self.format, pts, sequence, false, data)
    }

    async fn stop(&mut self) -> Result<(), MediaError> {
        self.pin = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn no_implicit_or_remote_selection() {
        for display in ["", "host:1", ":1.0", ":65536"] {
            assert!(IsolatedWindowProvider::candidates(display).is_err());
        }
        for (id, display, xid) in [
            ("", ":1", 1),
            ("w", "", 1),
            ("w", "host:1", 1),
            ("w", ":1", 0),
        ] {
            assert!(IsolatedWindowProvider::select(id, display, xid).is_err());
        }
    }

    const PRODUCER: &str = r#"
import os, sys
from Xlib import display, X, Xatom
from Xlib.ext import composite
from Xlib.protocol import request
d = display.Display(os.environ['DISPLAY'])
d.composite_query_version()
root = d.screen().root
w = root.create_window(5,5,32,16,0,24,background_pixel=0xff0000)
w.set_wm_name('Private\nTest')
w.composite_redirect_window(composite.RedirectAutomatic)
w.map()
cover = root.create_window(5,5,32,16,0,24,background_pixel=0x0000ff)
cover.map()
dock = root.create_window(50,50,8,8,0,24)
dock.change_property(d.intern_atom('_NET_WM_WINDOW_TYPE'), Xatom.ATOM, 32,
                     [d.intern_atom('_NET_WM_WINDOW_TYPE_DOCK')])
dock.composite_redirect_window(composite.RedirectAutomatic)
dock.map()
d.sync()
print(os.environ['DISPLAY'], os.environ['XAUTHORITY'], w.id, root.id, cover.id)
for cmd in sys.stdin:
    if cmd == 'ewmh\n':
        root.change_property(d.intern_atom('_NET_CLIENT_LIST'), Xatom.WINDOW, 32, [root.id, w.id, w.id])
        w.change_property(d.intern_atom('_NET_WM_NAME'), d.intern_atom('UTF8_STRING'), 8,
                          ('Review\t' + 'é' * 200).encode())
    elif cmd == 'paint\n':
        w.change_attributes(background_pixel=0x00ff00)
        w.clear_area()
    elif cmd == 'remap\n':
        w.unmap()
        w.map()
    elif cmd == 'reuse\n':
        request.DestroyWindow(display=w.display, window=w.id)
        request.CreateWindow(display=w.display, wid=w.id, parent=root.id, depth=24,
            x=5, y=5, width=32, height=16, border_width=0, window_class=X.InputOutput,
            visual=X.CopyFromParent, attrs={'background_pixel':0xffff00})
        w.composite_redirect_window(composite.RedirectAutomatic)
        w.map()
    elif cmd == 'destroy\n':
        w.destroy()
    d.sync()
    print('ok')
"#;

    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }

    #[tokio::test]
    #[ignore = "requires xvfb-run, xauth and python3-xlib; creates a private display"]
    async fn private_xvfb_isolates_occlusion_and_invalidates_reused_xid() {
        let mut server = Server(
            Command::new("xvfb-run")
                .env_remove("DISPLAY")
                .env_remove("XAUTHORITY")
                .args([
                    "-a",
                    "-s",
                    "-screen 0 128x128x24 -nolisten tcp",
                    "/usr/bin/python3",
                    "-I",
                    "-B",
                    "-u",
                    "-c",
                    PRODUCER,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut lines = BufReader::new(server.0.stdout.take().unwrap()).lines();
        let header = lines.next().unwrap().unwrap();
        let parts: Vec<_> = header.split_whitespace().collect();
        let select = |index: usize| {
            let mut command = Command::new("/usr/bin/python3");
            command.env("XAUTHORITY", parts[1]);
            IsolatedWindowProvider::bind(
                "test",
                parts[0],
                parts[index].parse().unwrap(),
                command,
                false,
            )
        };
        let mut send = |cmd: &str| {
            writeln!(server.0.stdin.as_mut().unwrap(), "{cmd}").unwrap();
            assert_eq!(lines.next().unwrap().unwrap(), "ok");
        };
        assert!(select(3).is_err()); // root
        assert!(select(4).is_err()); // no existing backing pixmap
        let discover = || {
            let mut items = IsolatedWindowProvider::discover(parts[0], || {
                let mut cmd = Command::new("/usr/bin/python3");
                cmd.env("XAUTHORITY", parts[1]);
                cmd
            })
            .unwrap();
            assert_eq!(items.len(), 1);
            items.pop().unwrap()
        };
        let xid = parts[2].parse::<u32>().unwrap();
        let (label, reviewed) = discover();
        assert_eq!(label, format!("PrivateTest (0x{xid:08x})"));
        let reviewed_token = reviewed.isolated_incarnation("selected-window").unwrap();
        send("ewmh");
        let (label, second) = discover();
        assert_eq!(label, format!("Review{} (0x{xid:08x})", "é".repeat(90)));
        assert!(second
            .open_isolated("selected-window", &reviewed_token)
            .is_err());
        let provider = select(2).unwrap();
        assert!(provider.open(&provider.enumerate().unwrap()[0]).is_err());
        let token = provider.isolated_incarnation("test").unwrap();
        assert!(provider.open_isolated("other", &token).is_err());
        assert!(provider.open_isolated("test", "stale").is_err());
        let mut source = provider.open_isolated("test", &token).unwrap();
        assert_eq!(source.format(), FrameFormat::rgb24(32, 16));
        assert_eq!(
            source.next_frame().await.unwrap().data(),
            [255, 0, 0].repeat(512)
        );
        send("paint");
        assert_eq!(
            source.next_frame().await.unwrap().data(),
            [0, 255, 0].repeat(512)
        );
        for action in ["remap", "reuse", "destroy"] {
            let old = select(2).unwrap();
            let before = old.isolated_incarnation("test").unwrap();
            let mut stream = old.open_isolated("test", &before).unwrap();
            send(action);
            assert!(reviewed.isolated_incarnation("selected-window").is_none());
            assert!(matches!(
                stream.next_frame().await,
                Err(MediaError::EndOfStream)
            ));
            assert!(old.isolated_incarnation("test").is_none());
            assert!(old.open_isolated("test", &before).is_err());
            assert!(old.enumerate().unwrap().is_empty());
            if action == "reuse" {
                let new = select(2).unwrap();
                assert!(new.open_isolated("test", &before).is_err());
                let after = new.isolated_incarnation("test").unwrap();
                let mut replacement = new.open_isolated("test", &after).unwrap();
                assert_eq!(
                    replacement.next_frame().await.unwrap().data(),
                    [255, 255, 0].repeat(512)
                );
            }
        }
        assert!(source.next_frame().await.is_err());
        source.stop().await.unwrap();
        source.stop().await.unwrap();
    }
}
