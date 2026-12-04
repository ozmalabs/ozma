// SPDX-License-Identifier: AGPL-3.0-only
//! Minimal STUN Binding client (RFC 5389) used for server-reflexive
//! candidate gathering.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use rand::RngCore;
use tokio::net::{lookup_host, UdpSocket};

use crate::error::{Result, TurnError};
use crate::message::{attr, Attribute, Class, Message, Method, TRANSACTION_ID_LEN};
use crate::server::StunServer;

/// Result of a STUN Binding transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StunBinding {
    /// Public address the STUN server observed.
    pub mapped_addr: SocketAddr,
    /// Round-trip time of the successful transaction.
    pub rtt: Duration,
}

/// Minimal STUN client.
#[derive(Clone, Copy, Debug, Default)]
pub struct StunClient;

impl StunClient {
    /// Send a Binding request to `server` and return the mapped address.
    pub async fn binding(server: &StunServer, timeout: Duration) -> Result<StunBinding> {
        let address = resolve(&server.authority()).await?;
        let bind = if address.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = UdpSocket::bind(bind).await?;
        socket.connect(address).await?;
        Self::binding_on(&socket, timeout).await
    }

    /// Send a Binding request on an already connected UDP socket.
    pub async fn binding_on(socket: &UdpSocket, timeout: Duration) -> Result<StunBinding> {
        let mut transaction_id = [0u8; TRANSACTION_ID_LEN];
        rand::rngs::OsRng.fill_bytes(&mut transaction_id);
        let request = Message::request(Method::Binding, transaction_id)
            .with(Attribute::text(attr::SOFTWARE, "ozma-turn/0.1"));
        let encoded = request.encode();
        let mut buffer = vec![0u8; 1500];
        let mut last_error = TurnError::Timeout;
        for _ in 0..=2 {
            let started = Instant::now();
            socket.send(&encoded).await?;
            let deadline = started + timeout;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match tokio::time::timeout(remaining, socket.recv(&mut buffer)).await {
                    Ok(Ok(length)) => {
                        let raw = &buffer[..length];
                        let Ok(message) = Message::decode(raw) else {
                            continue;
                        };
                        if message.attribute(attr::FINGERPRINT).is_some()
                            && !Message::verify_fingerprint(raw)
                        {
                            continue;
                        }
                        if message.transaction_id != transaction_id
                            || message.class != Class::Success
                            || message.method != Method::Binding
                        {
                            continue;
                        }
                        let mapped = message
                            .attribute(attr::XOR_MAPPED_ADDRESS)
                            .and_then(|attribute| attribute.parse_xor_address(&transaction_id))
                            .or_else(|| {
                                message
                                    .attribute(attr::MAPPED_ADDRESS)
                                    .and_then(Attribute::parse_mapped_address)
                            })
                            .ok_or_else(|| {
                                TurnError::Protocol(
                                    "STUN Binding response has no mapped address".to_string(),
                                )
                            })?;
                        return Ok(StunBinding {
                            mapped_addr: mapped,
                            rtt: started.elapsed(),
                        });
                    }
                    Ok(Err(error)) => return Err(TurnError::Io(error)),
                    Err(_) => break,
                }
            }
            last_error = TurnError::Timeout;
        }
        Err(last_error)
    }
}

async fn resolve(authority: &str) -> Result<SocketAddr> {
    let mut addresses = lookup_host(authority).await.map_err(TurnError::Io)?;
    addresses.next().ok_or_else(|| {
        TurnError::Config(format!(
            "STUN server '{authority}' resolved to no addresses"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_result_is_comparable() {
        let binding = StunBinding {
            mapped_addr: "192.0.2.1:1234".parse().unwrap(),
            rtt: Duration::from_millis(10),
        };
        assert_eq!(binding.mapped_addr.port(), 1234);
    }
}
