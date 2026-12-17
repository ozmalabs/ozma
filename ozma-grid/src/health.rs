// SPDX-License-Identifier: AGPL-3.0-only
//! The Desk health loop (`GridService._health_loop`, `_check_desk_health`).
//!
//! Every [`HEALTH_INTERVAL`] each Desk is polled in turn with
//! `GET http://<host>:<port>/api/v1/status`, without credentials or TLS
//! (legacy defect 7). A Desk that stops answering is marked offline, its
//! claims fail over and its Feeds go offline; one that answers again comes
//! back online with its Feeds. As in Python an error in failover ends the
//! round, and the online changes themselves are not saved.
//!
//! Destinations must be allowed by the `desk-health` network lease (egress
//! profile `grid-desks`). A Desk outside the profile is never contacted and
//! counts as not answering.

use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::leases::EgressGrant;
use crate::model::{desk, monotonic, Grid};
use crate::pyvalue::{py_str, truthy};

pub const HEALTH_INTERVAL: Duration = Duration::from_secs(5);
/// `urlopen(url, timeout=3)` inside `wait_for(..., timeout=4.0)`.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(4);
const SOCKET_TIMEOUT: Duration = Duration::from_secs(3);

pub type Shared = Arc<Mutex<Grid>>;

fn lock(g: &Shared) -> std::sync::MutexGuard<'_, Grid> {
    g.lock().unwrap_or_else(|e| e.into_inner())
}

/// Run the loop until the task is aborted.
pub async fn run(grid: Shared, egress: Option<EgressGrant>) {
    loop {
        round(&grid, egress.as_ref()).await;
        tokio::time::sleep(HEALTH_INTERVAL).await;
    }
}

/// One pass over the Desks.
pub async fn round(grid: &Shared, egress: Option<&EgressGrant>) {
    let desks: Vec<_> = lock(grid).desks.values().cloned().collect();
    for d in desks {
        let (host, port) = {
            let g = desk(&d);
            (py_str(&g.host), py_str(&g.port))
        };
        let alive = check(&host, &port, egress).await;
        let mut grid = lock(grid);
        let (id, online, name) = {
            let g = desk(&d);
            (g.id.clone(), truthy(&g.online), g.name.clone())
        };
        if !alive && online {
            {
                let mut g = desk(&d);
                g.online = json!(false);
                g.last_seen = json!(monotonic());
            }
            tracing::warn!(desk = %name, "Desk offline — triggering failover");
            if let Err(e) = grid.do_failover(&id) {
                tracing::error!(error = ?e, "Grid health loop error");
                return;
            }
            grid.set_feeds_online(&id, false);
        } else if alive && !online {
            {
                let mut g = desk(&d);
                g.online = json!(true);
                g.last_seen = json!(monotonic());
            }
            tracing::info!(desk = %name, "Desk back online");
            grid.set_feeds_online(&id, true);
        }
    }
}

/// Whether the Desk answers `GET /api/v1/status` with a status below 400
/// (`urlopen` raises for 4xx and 5xx).
pub async fn check(host: &str, port: &str, egress: Option<&EgressGrant>) -> bool {
    let Ok(port) = port.parse::<u16>() else {
        return false;
    };
    let fut = async {
        let addrs: Vec<std::net::SocketAddr> = match tokio::net::lookup_host((host, port)).await {
            Ok(a) => a.collect(),
            Err(_) => return false,
        };
        let ips: Vec<IpAddr> = addrs.iter().map(|a| a.ip()).collect();
        match egress {
            Some(e) if e.allows(host, port, &ips) => {}
            _ => {
                tracing::debug!(host, port, "desk outside the grid-desks egress profile; not contacted");
                return false;
            }
        }
        // As socket.create_connection: the first address that connects.
        for addr in addrs {
            if let Ok(Ok(stream)) = tokio::time::timeout(SOCKET_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
                return tokio::time::timeout(SOCKET_TIMEOUT, get_status(stream, host, port))
                    .await
                    .unwrap_or(false);
            }
        }
        false
    };
    tokio::time::timeout(CHECK_TIMEOUT, fut).await.unwrap_or(false)
}

async fn get_status(mut s: tokio::net::TcpStream, host: &str, port: u16) -> bool {
    let req = format!(
        "GET /api/v1/status HTTP/1.1\r\nAccept-Encoding: identity\r\nHost: {host}:{port}\r\nUser-Agent: ozma-grid\r\nConnection: close\r\n\r\n"
    );
    if s.write_all(req.as_bytes()).await.is_err() {
        return false;
    }
    let mut head = Vec::new();
    let mut buf = [0u8; 512];
    while !head.windows(2).any(|w| w == b"\r\n") && head.len() < 4096 {
        match s.read(&mut buf).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    let line = String::from_utf8_lossy(&head);
    let code = line.split_whitespace().nth(1).and_then(|c| c.parse::<u16>().ok());
    matches!(code, Some(c) if (100..400).contains(&c))
}

/// A Desk's status as the loop last saw it (for tests).
pub fn online(grid: &Shared, key: &Value) -> Option<bool> {
    lock(grid).desks.get(key).map(|d| truthy(&desk(d).online))
}
