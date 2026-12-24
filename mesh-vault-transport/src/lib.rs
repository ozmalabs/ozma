//! Synthetic loopback peers. Distinct operation and snapshot trials.
#![forbid(unsafe_code)]
use mesh_vault_policy::{fixture::Scenario, Operation};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::Duration,
};

struct Identity(CertificateDer<'static>, PrivateKeyDer<'static>);
fn identity(name: &str) -> Identity {
    let pair = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
    Identity(
        pair.cert.der().clone(),
        PrivatePkcs8KeyDer::from(pair.key_pair.serialize_der()).into(),
    )
}
fn roots(cert: &CertificateDer<'static>) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    roots
}
fn limits(s: TcpStream) -> io::Result<TcpStream> {
    let timeout = Some(Duration::from_secs(4));
    s.set_read_timeout(timeout)?;
    s.set_write_timeout(timeout)?;
    Ok(s)
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Case {
    Allowed,
    NoGrant,
    Revoked,
    RevokedBeforeDispatch,
    WrongPeer,
    WrongAuthority,
    WrongName,
}
type Sender = StreamOwned<ServerConnection, TcpStream>;
type Receiver = StreamOwned<ClientConnection, TcpStream>;
fn server_config(authority: &Identity, device: &CertificateDer<'static>) -> ServerConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots(device)), provider)
                .build()
                .unwrap(),
        )
        .with_single_cert(vec![authority.0.clone()], authority.1.clone_key())
        .unwrap()
}
fn receiver(
    client: TcpStream,
    caller: &Identity,
    root: &CertificateDer<'static>,
    wrong_name: bool,
) -> io::Result<Receiver> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots(root))
        .with_client_auth_cert(vec![caller.0.clone()], caller.1.clone_key())
        .unwrap();
    let name = if wrong_name {
        "different.example"
    } else {
        "localhost"
    };
    Ok(StreamOwned::new(
        ClientConnection::new(Arc::new(config), name.try_into().unwrap())
            .map_err(io::Error::other)?,
        limits(client)?,
    ))
}
fn endpoints(case: Case) -> (Sender, Receiver, CertificateDer<'static>) {
    let authority = identity("localhost");
    let device = identity("device.example");
    let other = identity("device.example");
    let server = server_config(&authority, &device.0);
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
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let client = TcpStream::connect_timeout(&address, Duration::from_secs(4)).unwrap();
    let (accepted, _) = listener.accept().unwrap();
    drop(listener);
    (
        StreamOwned::new(
            ServerConnection::new(Arc::new(server)).unwrap(),
            limits(accepted).unwrap(),
        ),
        receiver(client, caller, root, case == Case::WrongName).unwrap(),
        device.0,
    )
}

/// Test harness only. The hook runs on the authority, never on the client.
/// The two policy checks model admission and a later dispatch boundary.
pub fn trial(case: Case, dispatch: impl FnOnce(&Scenario) -> bool + Send + 'static) -> bool {
    let (mut io, mut client, device) = endpoints(case);
    let serving = thread::spawn(move || -> io::Result<bool> {
        let mut request = [0; 4];
        io.read_exact(&mut request)?;
        if io.conn.peer_certificates() != Some(&[device][..]) || &request != b"use1" {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // Only the enrolled certificate maps to this preconfigured device. The
        // delegation is independent and is never supplied by the transport.
        let mut s = Scenario::personal();
        if case == Case::Revoked {
            s.policy.revoke(s.grant.subject.device).unwrap();
        }
        let grant = (case != Case::NoGrant).then_some(s.grant);
        let admitted = s.policy.capability(s.context, s.request, grant) == Ok(Operation::Use);
        if case == Case::RevokedBeforeDispatch {
            assert!(admitted);
            s.policy.revoke(s.grant.subject.device).unwrap();
        }
        let ok = admitted && s.decide() == Ok(Operation::Use) && dispatch(&s);
        io.write_all(&[u8::from(ok)])?;
        io.flush()?;
        Ok(ok)
    });
    let mut result = [0; 1];
    let outcome = client
        .write_all(b"use1")
        .and_then(|_| client.read_exact(&mut result));
    drop(client);
    let decision = serving.join().unwrap();
    match case {
        Case::Allowed | Case::NoGrant | Case::Revoked | Case::RevokedBeforeDispatch => {
            outcome.unwrap();
            let ok = decision.unwrap();
            assert_eq!(result[0], u8::from(ok));
            ok
        }
        _ => {
            let err = if case == Case::WrongPeer {
                assert!(outcome.is_err());
                decision.unwrap_err()
            } else {
                assert!(decision.is_err());
                outcome.unwrap_err()
            };
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(matches!(
                err.get_ref()
                    .and_then(|cause| cause.downcast_ref::<rustls::Error>()),
                Some(rustls::Error::InvalidCertificate(_))
            ));
            false
        }
    }
}

const MAX_IMAGE: u64 = 4 * 1024 * 1024;

fn receive(mut input: impl Read, mut output: impl Write) -> io::Result<u64> {
    let mut header = [0; 8];
    input.read_exact(&mut header)?;
    let length = u64::from_be_bytes(header);
    if !(1..=MAX_IMAGE).contains(&length) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if io::copy(&mut input.take(length), &mut output)? != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    output.flush()?;
    Ok(length)
}

/// Disposable encrypted snapshot trial for the fixed personal vault and device 2.
/// The trusted harness owns both files. Discard destination on any error.
pub fn snapshot_trial(case: Case, source: std::fs::File, target: std::fs::File) -> io::Result<u64> {
    let (server, mut client, peer) = endpoints(case);
    let serving = thread::spawn(move || send_snapshot(case, source, server, peer));
    let result = client
        .write_all(b"rep1")
        .and_then(|_| receive(&mut client, &target));
    drop(client);
    let sent = serving.join().map_err(|_| io::ErrorKind::Other)??;
    let received = result?;
    if sent != received {
        return Err(io::ErrorKind::InvalidData.into());
    }
    target.sync_all()?;
    Ok(received)
}

fn send_snapshot(
    case: Case,
    mut source: std::fs::File,
    mut server: StreamOwned<ServerConnection, impl Read + Write>,
    peer: CertificateDer<'static>,
) -> io::Result<u64> {
    use mesh_vault_policy::Replica;
    let mut request = [0; 4];
    server.read_exact(&mut request)?;
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    if request != *b"rep1" || server.conn.peer_certificates() != Some(&[peer][..]) {
        return Err(denied());
    }
    let mut s = Scenario::personal();
    if case != Case::NoGrant {
        s.policy.approve_replica(2).map_err(|_| denied())?;
    }
    if case == Case::Revoked {
        s.policy.revoke(2).map_err(|_| denied())?;
    }
    let r = Replica::provision(&s.policy, s.context, 2).map_err(|_| denied())?;
    let length = source.metadata()?.len();
    if !(1..=MAX_IMAGE).contains(&length) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if case == Case::RevokedBeforeDispatch {
        s.policy.revoke(2).map_err(|_| denied())?;
    }
    Replica::restore(&s.policy, s.context, r.snapshot(), Some(&r.checkpoint()))
        .map_err(|_| denied())?;
    server.write_all(&length.to_be_bytes())?;
    let sent = io::copy(&mut (&mut source).take(length), &mut server)?;
    server.flush()?;
    if sent != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(sent)
}

#[cfg(unix)]
mod process;
#[cfg(unix)]
pub use process::{process_snapshot_trial, snapshot_peer_main};

#[test]
fn bounded_snapshot_frames() {
    for len in [0, MAX_IMAGE + 1, u64::MAX] {
        assert_eq!(
            receive(&len.to_be_bytes()[..], io::sink())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    assert_eq!(
        receive(&10u64.to_be_bytes()[..], io::sink())
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
}
#[test]
fn authenticated_peer_still_requires_policy() {
    for c in [
        Case::Allowed,
        Case::NoGrant,
        Case::Revoked,
        Case::RevokedBeforeDispatch,
    ] {
        assert_eq!(
            trial(c, move |_| {
                assert_eq!(c, Case::Allowed);
                true
            }),
            c == Case::Allowed
        );
    }
}
#[test]
fn reject_untrusted_endpoint_or_device() {
    for c in [Case::WrongPeer, Case::WrongAuthority, Case::WrongName] {
        assert!(!trial(c, |_| panic!("untrusted peer dispatched")));
    }
}
