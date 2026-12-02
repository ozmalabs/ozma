//! Unix-domain-socket IPC server.
//!
//! Each connected client receives every [`ControlEvent`] as a
//! newline-delimited JSON string.  The server also accepts newline-delimited
//! JSON commands from clients (reserved for future use; currently echoed as
//! `{"ok":true}`).

use anyhow::Result;
use std::path::PathBuf;
use tokio::{
    io::{AsyncBufRead, AsyncWriteExt, BufReader},
    net::UnixListener,
    sync::broadcast,
};
use tracing::{debug, info, warn};

/// Maximum size of one newline-delimited IPC command.
const MAX_IPC_LINE_BYTES: usize = 1024 * 1024;

/// Start the IPC server and block until the process receives SIGINT/SIGTERM.
pub async fn serve(sock_path: PathBuf, tx: broadcast::Sender<String>) -> Result<()> {
    // Remove stale socket file from a previous run.
    if sock_path.exists() {
        std::fs::remove_file(&sock_path)?;
    }

    let listener = UnixListener::bind(&sock_path)?;
    info!("IPC server listening on {}", sock_path.display());

    loop {
        match listener.accept().await {
            Ok((stream, _addr)) => {
                let rx = tx.subscribe();
                tokio::spawn(async move {
                    if let Err(e) = handle_client(stream, rx).await {
                        debug!("IPC client disconnected: {e}");
                    }
                });
            }
            Err(e) => {
                warn!("IPC accept error: {e}");
            }
        }
    }
}

async fn handle_client(
    stream: tokio::net::UnixStream,
    mut rx: broadcast::Receiver<String>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    info!("IPC client connected");

    loop {
        tokio::select! {
            // Forward broadcast events to this client.
            event = rx.recv() => {
                match event {
                    Ok(json) => {
                        writer.write_all(json.as_bytes()).await?;
                        writer.write_all(b"\n").await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!("IPC client lagged, dropped {n} events");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            // Read commands from client (reserved; respond with ok).
            line = read_bounded_line(&mut reader) => {
                match line? {
                    Some(cmd) => {
                        debug!("IPC command received: {cmd}");
                        writer.write_all(b"{\"ok\":true}\n").await?;
                    }
                    None => break, // client disconnected
                }
            }
        }
    }

    info!("IPC client disconnected");
    Ok(())
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    loop {
        let (take, newline) = {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                if bytes.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(String::from_utf8(bytes)?));
            }
            let newline = chunk.iter().position(|byte| *byte == b'\n');
            let take = newline.map_or(chunk.len(), |position| position + 1);
            if bytes
                .len()
                .checked_add(take)
                .is_none_or(|size| size > MAX_IPC_LINE_BYTES)
            {
                anyhow::bail!("IPC command exceeds the {MAX_IPC_LINE_BYTES} byte limit");
            }
            bytes.extend_from_slice(&chunk[..take]);
            (take, newline.is_some())
        };
        reader.consume(take);
        if newline {
            return Ok(Some(String::from_utf8(bytes)?));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn oversized_command_is_rejected_before_allocation() {
        let (mut writer, reader) = tokio::io::duplex(MAX_IPC_LINE_BYTES + 2);
        let payload = vec![b'x'; MAX_IPC_LINE_BYTES + 1];
        writer.write_all(&payload).await.unwrap();
        let mut reader = BufReader::new(reader);
        assert!(read_bounded_line(&mut reader).await.is_err());
    }
}
