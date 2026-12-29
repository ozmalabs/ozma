use std::time::{Duration, SystemTime, UNIX_EPOCH};
use wtransport::{tls::Sha256DigestFmt, Endpoint, Identity, ServerConfig};

fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = std::env::var("FIXTURE_TOKEN")?;
    assert_eq!(token.len(), 64);
    let identity = Identity::self_signed(["127.0.0.1"])?;
    let pin = identity.certificate_chain().as_slice()[0].hash();
    let server = Endpoint::server(
        ServerConfig::builder()
            .with_bind_address("127.0.0.1:0".parse()?)
            .with_identity(identity)
            .build(),
    )?;
    println!(
        "{} {}",
        server.local_addr()?,
        pin.fmt(Sha256DigestFmt::BytesArray)
    );
    let connection = loop {
        let request = server.accept().await.await?;
        if request.origin() == Some("http://127.0.0.1")
            && request.path() == format!("/media/{token}")
        {
            break request.accept().await?;
        }
        request.forbidden().await;
        println!("denied");
    };
    println!("accepted");
    let revoke = tokio::time::sleep(Duration::from_millis(2600));
    tokio::pin!(revoke);
    let mut revoked = false;
    loop {
        tokio::select! {
            _ = &mut revoke, if !revoked => {
                revoked = true;
                println!("revoke {}", now());
                let mut control = connection.open_uni().await?.await?;
                control.write_all(&[1]).await?;
                control.finish().await?;
            }
            packet = connection.receive_datagram() => {
                let packet = packet?;
                assert!(matches!((packet[0], packet.len()), (0, 240) | (1, 1100)));
                let seq = u32::from_be_bytes(packet[1..5].try_into()?);
                let state = if revoked { "discard" } else { "receipt" };
                println!("{state} {} {} {seq}", now(), packet[0]);
            }
            incoming = server.accept(), if revoked => {
                let request = incoming.await?;
                assert_eq!(request.path(), format!("/media/{token}"));
                request.forbidden().await;
                println!("replay_denied");
                tokio::time::sleep(Duration::from_millis(200)).await;
                break;
            }
        }
    }
    Ok(())
}
