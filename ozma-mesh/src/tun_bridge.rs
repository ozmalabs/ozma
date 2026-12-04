//! Linux TUN bridge for a [`MeshLink`].
//!
//! This is the production attachment point between the persistent mesh TUN
//! interface and either mesh transport. It reuses the existing bounded
//! [`PacketPump`]; no new packet path is introduced. The module is feature
//! gated (`tun`) and Linux-only, and requires root/`/dev/net/tun` at runtime.
//! Unit and integration tests use in-memory [`TunnelIo`] endpoints instead.
//!
//! The interface MTU is set from [`MeshLink::mtu`] after the link is
//! established so the host does not emit packets larger than the negotiated
//! QUIC datagram budget.

use std::sync::Arc;

use async_trait::async_trait;
use tracing::debug;

use crate::error::MeshError;
use crate::pump::{PacketPump, PumpConfig, PumpError, SystemTunProvider, TunProvider, TunnelIo};
use crate::transport::MeshLink;

/// Adapts a [`MeshLink`] to the packet pump's [`TunnelIo`] seam.
pub struct LinkTunnelIo {
    link: Arc<dyn MeshLink>,
}

impl LinkTunnelIo {
    pub fn new(link: Arc<dyn MeshLink>) -> Self {
        Self { link }
    }
}

#[async_trait]
impl TunnelIo for LinkTunnelIo {
    async fn mtu(&self) -> Result<usize, PumpError> {
        Ok(self.link.mtu())
    }

    async fn send_packet(&self, packet: &[u8]) -> Result<(), PumpError> {
        self.link
            .send_packet(packet)
            .await
            .map(|_| ())
            .map_err(|error| match error {
                MeshError::NoRoute(reason) => PumpError::no_route(reason),
                MeshError::TunnelPacketTooLarge { size, limit } => {
                    PumpError::packet_too_large(size, limit)
                }
                other => PumpError::tunnel_send(other.to_string()),
            })
    }

    async fn recv_packet(&self, buffer: &mut [u8]) -> Result<usize, PumpError> {
        let packet = self
            .link
            .recv_packet()
            .await
            .map_err(|error| PumpError::tunnel_receive(error.to_string()))?;
        if packet.len() > buffer.len() {
            return Err(PumpError::packet_too_large(packet.len(), buffer.len()));
        }
        buffer[..packet.len()].copy_from_slice(&packet);
        Ok(packet.len())
    }
}

/// Attach `link` to the existing persistent TUN `interface` and start both
/// pump directions.
pub async fn start_tun_bridge(
    interface: &str,
    link: Arc<dyn MeshLink>,
    config: PumpConfig,
) -> Result<PacketPump, PumpError> {
    let link_mtu = link.mtu();
    let tun = SystemTunProvider::new().open(interface, link_mtu).await?;
    let pump = PacketPump::new(tun, Arc::new(LinkTunnelIo::new(link)), config);
    pump.start()?;
    debug!(interface, link_mtu, "mesh TUN bridge started");
    Ok(pump)
}
