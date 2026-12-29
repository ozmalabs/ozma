//! The channel owns the data. A nonblocking socket makes it pollable alongside
//! display, evdev and network descriptors. Drain the socket BEFORE the queue.
#[cfg(feature = "network")]
use std::time::Duration;
use std::{
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixStream,
    },
    sync::{mpsc, Arc},
};

pub struct Sender<T>(mpsc::SyncSender<T>, Arc<UnixStream>);
pub struct Receiver<T>(mpsc::Receiver<T>, UnixStream);

pub fn channel<T>(capacity: usize) -> Result<(Sender<T>, Receiver<T>), String> {
    let (tx, rx) = mpsc::sync_channel(capacity);
    let (a, b) = UnixStream::pair().map_err(|e| e.to_string())?;
    for s in [&a, &b] {
        s.set_nonblocking(true).map_err(|e| e.to_string())?;
    }
    Ok((Sender(tx, Arc::new(a)), Receiver(rx, b)))
}
impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), self.1.clone())
    }
}
impl<T> Sender<T> {
    #[cfg(feature = "network")]
    pub(crate) fn notifier(&self) -> impl Fn() + Send + 'static {
        let writer = Arc::downgrade(&self.1);
        move || {
            if let Some(writer) = writer.upgrade() {
                let _ = (&*writer).write(&[1]);
            }
        }
    }
    fn wake(&self) {
        // A full buffer already signals readiness. A disconnected peer has exited.
        while matches!((&*self.1).write(&[1]),Err(e) if e.kind()==ErrorKind::Interrupted) {}
    }
    pub fn send(&self, item: T) -> Result<(), mpsc::SendError<T>> {
        self.0.send(item)?;
        self.wake();
        Ok(())
    }
    pub fn try_send(&self, item: T) -> Result<(), mpsc::TrySendError<T>> {
        self.0.try_send(item)?;
        self.wake();
        Ok(())
    }
}
impl<T> Receiver<T> {
    pub fn wake_fd(&self) -> RawFd {
        self.1.as_raw_fd()
    }
    pub fn drain_wake(&self) {
        let mut buf = [0; 256];
        loop {
            match (&self.1).read(&mut buf) {
                Ok(0) => break,
                Ok(_) => (),
                Err(e) if e.kind() == ErrorKind::Interrupted => (),
                Err(_) => break,
            }
        }
    }
    pub fn try_recv(&self) -> Result<T, mpsc::TryRecvError> {
        self.0.try_recv()
    }
    #[cfg(feature = "network")]
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, mpsc::RecvTimeoutError> {
        self.0.recv_timeout(timeout)
    }
}

#[test]
fn bounded_and_pollable() {
    let (tx, rx) = channel(1).unwrap();
    let mut fd = libc::pollfd {
        fd: rx.wake_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    tx.clone().send(1).unwrap();
    assert!(tx.try_send(2).is_err());
    assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 1);
    rx.drain_wake();
    assert_eq!(rx.try_recv(), Ok(1));
    assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 0);
    drop(tx);
    assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 1);
}
