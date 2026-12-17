// SPDX-License-Identifier: AGPL-3.0-only
//! `_ozma-grid._tcp.local.` announcement (`GridService.start`), under the
//! shared `mdns` port lease (`udp:5353`).
//!
//! Like Python it announces the `grid.port` setting (default 7381), which
//! nothing binds (legacy defect 8), with TXT `proto=1` and `name=<grid
//! name>`. Python announces the one address `_local_ip()` finds; libmdns
//! announces every non-loopback interface unless given that address.

use std::net::IpAddr;

/// Keeps the announcement alive; dropping it withdraws the record.
pub struct Announcement {
    _service: libmdns::Service,
    _responder: libmdns::Responder,
}

/// `GridService._local_ip`: the source address of a route to 8.8.8.8
/// (no packet is sent), or loopback.
pub fn local_ip() -> IpAddr {
    let probe = || -> std::io::Result<IpAddr> {
        let s = std::net::UdpSocket::bind("0.0.0.0:0")?;
        s.connect("8.8.8.8:80")?;
        Ok(s.local_addr()?.ip())
    };
    probe().unwrap_or(IpAddr::from([127, 0, 0, 1]))
}

pub fn announce(name: &str, port: u16) -> std::io::Result<Announcement> {
    let ip = local_ip();
    let responder = if ip.is_loopback() {
        libmdns::Responder::new()?
    } else {
        libmdns::Responder::new_with_ip_list(vec![ip])?
    };
    let name_txt = format!("name={name}");
    if name_txt.len() > 255 {
        return Err(std::io::Error::other("grid name too long for a TXT entry"));
    }
    let service = responder.register("_ozma-grid._tcp".into(), name.to_string(), port, &["proto=1", &name_txt]);
    tracing::info!(name, %ip, port, "Grid service started");
    Ok(Announcement {
        _service: service,
        _responder: responder,
    })
}
