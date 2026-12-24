use super::*;
use std::{
    fs::File,
    io::{Seek, SeekFrom},
    net::Ipv4Addr,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Child, Command, Stdio},
    time::Instant,
};

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FIELD: usize = 4096;

struct Peer(Child);
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn remaining(end: Instant) -> io::Result<Duration> {
    end.checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(io::ErrorKind::TimedOut.into())
}

// Recompute the budget for each socket operation, including partial TLS records.
struct Timed(TcpStream, Instant);
impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.set_read_timeout(Some(remaining(self.1)?))?;
        self.0.read(buf)
    }
}
impl Write for Timed {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.set_write_timeout(Some(remaining(self.1)?))?;
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Unix-only synthetic trial. `helper` must be the trusted absolute path to
/// this crate's `snapshot-peer` executable. Supply a regular encrypted image
/// and an empty private staging file. Discard staging on any error.
pub fn process_snapshot_trial(
    case: Case,
    mut source: File,
    mut target: File,
    helper: &Path,
) -> io::Result<u64> {
    let meta = target.metadata()?;
    if !helper.is_absolute() || !source.metadata()?.is_file() || !meta.is_file() || meta.len() != 0
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    source.seek(SeekFrom::Start(0))?;
    target.seek(SeekFrom::Start(0))?;
    let authority = identity("localhost");
    let device = identity("device.example");
    let other = identity("device.example");
    let server = ServerConnection::new(Arc::new(server_config(&authority, &device.0)))
        .map_err(io::Error::other)?;
    let caller = if case == Case::WrongPeer {
        &other
    } else {
        &device
    };
    let root = if case == Case::WrongAuthority {
        &other.0
    } else {
        &authority.0
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let (mut control, input) = UnixStream::pair()?;
    let end = Instant::now() + TIMEOUT;
    let mut peer = Peer(
        Command::new(helper)
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(input)))
            .stdout(target.try_clone()?)
            .stderr(Stdio::null())
            .spawn()?,
    );

    // One-use client credentials only. Neither the server key nor any vault
    // unlock material is part of this private bootstrap message.
    control.set_write_timeout(Some(remaining(end)?))?;
    control.write_all(&listener.local_addr()?.port().to_be_bytes())?;
    control.write_all(&[u8::from(case == Case::WrongName)])?;
    for field in [root.as_ref(), caller.0.as_ref(), caller.1.secret_der()] {
        if field.len() > MAX_FIELD {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        control.set_write_timeout(Some(remaining(end)?))?;
        control.write_all(&(field.len() as u16).to_be_bytes())?;
        control.write_all(field)?;
    }
    drop(control);
    let socket = loop {
        remaining(end)?;
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if peer.0.try_wait()?.is_some() {
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    };
    drop(listener);
    socket.set_nonblocking(false)?;
    let sent = send_snapshot(
        case,
        source,
        StreamOwned::new(server, Timed(socket, end)),
        device.0,
    )?;
    let status = loop {
        remaining(end)?;
        if let Some(status) = peer.0.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(5));
    };
    if !status.success() || target.metadata()?.len() != sent {
        return Err(io::ErrorKind::InvalidData.into());
    }
    target.sync_all()?;
    Ok(sent)
}

/// Entry point exclusively for the disposable snapshot-peer binary.
#[doc(hidden)]
pub fn snapshot_peer_main() -> io::Result<()> {
    thread::spawn(|| {
        thread::sleep(TIMEOUT);
        std::process::exit(1);
    });
    let mut input = io::stdin().lock();
    let mut header = [0; 3];
    input.read_exact(&mut header)?;
    let port = u16::from_be_bytes([header[0], header[1]]);
    if port == 0 || header[2] > 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut field = || -> io::Result<Vec<u8>> {
        let mut size = [0; 2];
        input.read_exact(&mut size)?;
        let size = u16::from_be_bytes(size) as usize;
        if !(1..=MAX_FIELD).contains(&size) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut data = vec![0; size];
        input.read_exact(&mut data)?;
        Ok(data)
    };
    let root = CertificateDer::from(field()?);
    let caller = Identity(
        CertificateDer::from(field()?),
        PrivatePkcs8KeyDer::from(field()?).into(),
    );
    let socket =
        TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(4))?;
    let mut client = receiver(socket, &caller, &root, header[2] == 1)?;
    client.write_all(b"rep1")?;
    receive(client, io::stdout().lock())?;
    Ok(())
}
