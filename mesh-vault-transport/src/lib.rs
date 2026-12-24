//! Synthetic loopback peers. Only a decision bit leaves the authority.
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
fn roots(id: &Identity) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.add(id.0.clone()).unwrap();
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
/// Test harness only. The hook runs on the authority, never on the client.
/// The two policy checks model admission and a later dispatch boundary.
pub fn trial(case: Case, dispatch: impl FnOnce(&Scenario) -> bool + Send + 'static) -> bool {
    let authority = identity("localhost");
    let device = identity("device.example");
    let other = identity("device.example");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server = ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots(&device)), provider.clone())
                .build()
                .unwrap(),
        )
        .with_single_cert(vec![authority.0.clone()], authority.1.clone_key())
        .unwrap();
    let caller = if case == Case::WrongPeer {
        &other
    } else {
        &device
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots(if case == Case::WrongAuthority {
            &other
        } else {
            &authority
        }))
        .with_client_auth_cert(vec![caller.0.clone()], caller.1.clone_key())
        .unwrap();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let client =
        limits(TcpStream::connect_timeout(&address, Duration::from_secs(4)).unwrap()).unwrap();
    let (accepted, _) = listener.accept().unwrap();
    drop(listener);
    let serving = thread::spawn(move || -> io::Result<bool> {
        let mut io = StreamOwned::new(
            ServerConnection::new(Arc::new(server)).unwrap(),
            limits(accepted)?,
        );
        let mut request = [0; 4];
        io.read_exact(&mut request)?;
        if io.conn.peer_certificates() != Some(&[device.0][..]) || &request != b"use1" {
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
    let name = if case == Case::WrongName {
        "different.example"
    } else {
        "localhost"
    };
    let mut io = StreamOwned::new(
        ClientConnection::new(Arc::new(config), name.try_into().unwrap()).unwrap(),
        client,
    );
    let mut result = [0; 1];
    let outcome = io
        .write_all(b"use1")
        .and_then(|_| io.read_exact(&mut result));
    drop(io);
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
