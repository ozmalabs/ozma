//! WireGuard tunnel management via boringtun.

use anyhow::Result;
use boringtun::noise::{Tunn, TunnResult};
use std::sync::Arc;
use tokio::net::UdpSocket;
use tokio::sync::Mutex;
use tracing::{debug, warn};

/// A single WireGuard peer tunnel.
pub struct WgTunnel {
    tunn: Arc<Mutex<Tunn>>,
    socket: Arc<UdpSocket>,
}

fn encapsulation_buffer_len(plaintext_len: usize) -> Result<usize> {
    plaintext_len
        .checked_add(148)
        .ok_or_else(|| anyhow::anyhow!("WireGuard encapsulation buffer length overflows"))
}

impl WgTunnel {
    /// Wrap an existing boringtun [`Tunn`] and UDP socket.
    pub fn new(tunn: Tunn, socket: UdpSocket) -> Self {
        Self {
            tunn: Arc::new(Mutex::new(tunn)),
            socket: Arc::new(socket),
        }
    }

    /// Encapsulate `plaintext` and send it to `peer_addr`.
    pub async fn send(&self, plaintext: &[u8], peer_addr: std::net::SocketAddr) -> Result<()> {
        let mut dst = vec![0u8; encapsulation_buffer_len(plaintext.len())?]; // WG overhead
        let mut tunn = self.tunn.lock().await;
        match tunn.encapsulate(plaintext, &mut dst) {
            TunnResult::WriteToNetwork(pkt) => {
                self.socket.send_to(pkt, peer_addr).await?;
                debug!(bytes = pkt.len(), "WG encapsulated → sent");
            }
            other => warn!(?other, "unexpected encapsulate result"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::encapsulation_buffer_len;

    #[test]
    fn encapsulation_buffer_size_rejects_overflow() {
        assert_eq!(encapsulation_buffer_len(1024).unwrap(), 1172);
        assert!(encapsulation_buffer_len(usize::MAX).is_err());
    }
}
