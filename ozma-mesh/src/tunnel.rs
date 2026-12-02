//! WireGuard tunnel management via boringtun.
//!
//! Each [`WgTunnel`] wraps a boringtun [`Tunn`] instance and a UDP socket.
//! Packets are read from the socket, decapsulated by boringtun, and the
//! plaintext is returned to the caller (and vice-versa for outbound traffic).
//!
//! In production the plaintext side is wired to a TUN interface; in tests
//! the plaintext side is inspected directly.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use boringtun::noise::{Tunn, TunnResult};
use tokio::net::UdpSocket;
use tracing::{debug, trace, warn};

use crate::error::MeshError;
use crate::keys::WgKeypair;
use crate::node::MeshNode;

/// Maximum buffer size for WireGuard packets.
const WG_BUF_SIZE: usize = 65535;
const WG_OVERHEAD_BYTES: usize = 148;

fn encapsulation_buffer_len(plaintext_len: usize) -> Result<usize, MeshError> {
    plaintext_len
        .checked_add(WG_OVERHEAD_BYTES)
        .filter(|&length| length <= WG_BUF_SIZE)
        .ok_or_else(|| {
            MeshError::TunnelError(format!(
                "WireGuard plaintext exceeds {} bytes",
                WG_BUF_SIZE - WG_OVERHEAD_BYTES
            ))
        })
}

/// A single WireGuard peer tunnel (one per remote peer).
pub struct WgTunnel {
    /// boringtun tunnel state machine.
    inner: Arc<Mutex<Tunn>>,
    /// Shared UDP socket (all peers share one socket on the local node).
    socket: Arc<UdpSocket>,
    /// Remote endpoint address.
    peer_addr: SocketAddr,
    /// Remote peer's mesh node info.
    pub peer: MeshNode,
}

impl WgTunnel {
    /// Create a new tunnel to `peer` using `keypair` as the local identity.
    ///
    /// `socket` must already be bound to the local WireGuard port.
    pub fn new(
        keypair: &WgKeypair,
        peer: MeshNode,
        peer_addr: SocketAddr,
        socket: Arc<UdpSocket>,
    ) -> Result<Self, MeshError> {
        let peer_pubkey_bytes = peer.wg_pubkey.to_bytes()?;
        let peer_static_public = x25519_dalek::PublicKey::from(peer_pubkey_bytes);

        let tunn = Tunn::new(
            keypair.private_bytes().into(),
            peer_static_public,
            None, // no pre-shared key
            None, // default keepalive
            0,    // index
            None, // rate limiter
        )
        .map_err(|e| MeshError::TunnelError(format!("boringtun init: {e}")))?;

        Ok(Self {
            inner: Arc::new(Mutex::new(tunn)),
            socket,
            peer_addr,
            peer,
        })
    }

    /// Encapsulate a plaintext IP packet and send it to the peer.
    pub async fn send_plaintext(&mut self, plaintext: &[u8]) -> Result<(), MeshError> {
        let mut dst = vec![0u8; encapsulation_buffer_len(plaintext.len())?];
        let result = { self.inner.lock().unwrap().encapsulate(plaintext, &mut dst) };
        match result {
            TunnResult::WriteToNetwork(packet) => {
                self.socket.send_to(packet, self.peer_addr).await?;
                trace!(peer = %self.peer.id, bytes = packet.len(), "WG encapsulated → sent");
            }
            TunnResult::Err(e) => {
                return Err(MeshError::TunnelError(format!("encapsulate: {e:?}")));
            }
            other => {
                debug!(peer = %self.peer.id, result = ?other, "encapsulate: unexpected result");
            }
        }
        Ok(())
    }

    /// Feed a raw UDP packet received from the network into boringtun.
    ///
    /// Returns the decapsulated plaintext IP packet if one is ready, or
    /// `None` if the packet was a handshake/keepalive with no payload yet.
    pub async fn receive_packet(
        &mut self,
        udp_packet: &[u8],
    ) -> Result<Option<Vec<u8>>, MeshError> {
        let mut dst = vec![0u8; WG_BUF_SIZE];
        let mut out_buf = vec![0u8; WG_BUF_SIZE];

        let result = {
            self.inner
                .lock()
                .unwrap()
                .decapsulate(None, udp_packet, &mut dst)
        };
        match result {
            TunnResult::WriteToNetwork(reply) => {
                // Handshake response — send it back, no plaintext yet.
                self.socket.send_to(reply, self.peer_addr).await?;
                // Drain any queued packets now that the handshake completed.
                loop {
                    let queued = {
                        self.inner
                            .lock()
                            .unwrap()
                            .decapsulate(None, &[], &mut out_buf)
                    };
                    match queued {
                        TunnResult::WriteToTunnelV4(pkt, _)
                        | TunnResult::WriteToTunnelV6(pkt, _) => {
                            return Ok(Some(pkt.to_vec()));
                        }
                        TunnResult::WriteToNetwork(pkt) => {
                            self.socket.send_to(pkt, self.peer_addr).await?;
                        }
                        _ => break,
                    }
                }
                Ok(None)
            }
            TunnResult::WriteToTunnelV4(pkt, _src) => {
                trace!(peer = %self.peer.id, bytes = pkt.len(), "WG decapsulated IPv4");
                Ok(Some(pkt.to_vec()))
            }
            TunnResult::WriteToTunnelV6(pkt, _src) => {
                trace!(peer = %self.peer.id, bytes = pkt.len(), "WG decapsulated IPv6");
                Ok(Some(pkt.to_vec()))
            }
            TunnResult::Err(e) => {
                warn!(peer = %self.peer.id, error = ?e, "WG decapsulate error");
                Err(MeshError::TunnelError(format!("decapsulate: {e:?}")))
            }
            TunnResult::Done => Ok(None),
        }
    }

    /// Send a WireGuard handshake initiation to the peer.
    ///
    /// The response is consumed by [`WgTunnel::recv_plaintext`] or
    /// [`WgTunnel::receive_packet`]; callers that use this standalone link
    /// must keep receiving.
    pub async fn initiate_handshake(&mut self) -> Result<(), MeshError> {
        let mut out = vec![0u8; 148];
        let result = {
            self.inner
                .lock()
                .unwrap()
                .format_handshake_initiation(&mut out, false)
        };
        match result {
            TunnResult::WriteToNetwork(packet) => {
                self.socket.send_to(packet, self.peer_addr).await?;
                debug!(peer = %self.peer.id, "WG handshake initiation sent");
            }
            TunnResult::Err(error) => {
                return Err(MeshError::TunnelError(format!(
                    "format_handshake_initiation: {error:?}"
                )));
            }
            other => {
                debug!(peer = %self.peer.id, result = ?other,
                       "WG handshake initiation produced no packet");
            }
        }
        Ok(())
    }

    /// Read one UDP datagram for this peer and decapsulate it.
    ///
    /// Datagrams from other source addresses are ignored (`Ok(None)`) so a
    /// standalone link cannot be fed by an unrelated sender. Handshake replies
    /// are sent internally, exactly as [`WgTunnel::receive_packet`].
    pub async fn recv_plaintext(&mut self) -> Result<Option<Vec<u8>>, MeshError> {
        let mut buffer = vec![0u8; WG_BUF_SIZE];
        let (length, source) = self.socket.recv_from(&mut buffer).await?;
        if source != self.peer_addr {
            trace!(peer = %self.peer.id, %source, "WG ignored datagram from unexpected source");
            return Ok(None);
        }
        self.receive_packet(&buffer[..length]).await
    }

    /// Boringtun tunnel statistics.
    ///
    /// Returns `(last_handshake_age, tx_bytes, rx_bytes, loss, rtt_ms)`.
    pub fn stats(&self) -> (Option<Duration>, usize, usize, f32, Option<u32>) {
        self.inner.lock().unwrap().stats()
    }

    /// Remote UDP endpoint for this peer.
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// Shared UDP socket used by this tunnel.
    pub fn socket(&self) -> Arc<UdpSocket> {
        Arc::clone(&self.socket)
    }

    /// Drive boringtun's timer (call periodically, e.g. every 100 ms).
    ///
    /// Sends keepalive / handshake-initiation packets as needed.
    pub async fn tick(&mut self) -> Result<(), MeshError> {
        let mut dst = vec![0u8; WG_BUF_SIZE];
        let result = { self.inner.lock().unwrap().update_timers(&mut dst) };
        match result {
            TunnResult::WriteToNetwork(pkt) => {
                self.socket.send_to(pkt, self.peer_addr).await?;
            }
            TunnResult::Err(e) => {
                return Err(MeshError::TunnelError(format!("timer: {e:?}")));
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{encapsulation_buffer_len, WG_BUF_SIZE};

    #[test]
    fn encapsulation_buffer_size_is_checked() {
        assert_eq!(encapsulation_buffer_len(1_500).unwrap(), 1_648);
        assert_eq!(
            encapsulation_buffer_len(WG_BUF_SIZE - 148).unwrap(),
            WG_BUF_SIZE
        );
        assert!(encapsulation_buffer_len(WG_BUF_SIZE - 147).is_err());
    }
}
