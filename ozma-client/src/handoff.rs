// SPDX-License-Identifier: AGPL-3.0-only
//! Overlap freshly authorised AVC receivers for the same continuous publication.
//! The caller supplies authenticated connections to the same pinned publisher
//! and verifies publication continuity. A source name alone cannot prove that
//! the encoder has not restarted. Use a new receiver after a sequence reset.

use crate::{ClientEvent, NativeSessionClient, VideoAssembler};
use anyhow::{ensure, Context};
use ozma_decode::{DecodeMeta, DecodedVideoFrame, H264Decoder, VideoDecoder};
use ozma_protocol::{ChannelKind, Permission, PermissionSet, Session, SessionEvent, TrackKind};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::task::JoinSet;

struct Input {
    client: NativeSessionClient,
    assembler: VideoAssembler,
    decoder: H264Decoder,
    first: bool,
    expires: Instant,
}

fn scope(session: &Session) -> anyhow::Result<()> {
    ensure!(
        session.state.is_active()
            && session.permissions == PermissionSet::from_iter([Permission::View]),
        "expected live view-only session"
    );
    let [track] = session.spec.tracks.as_slice() else {
        anyhow::bail!("expected one capture track")
    };
    ensure!(
        track.kind == TrackKind::Capture
            && !track.hdr
            && track
                .source_id
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty()),
        "expected named SDR capture"
    );
    Ok(())
}

fn compatible(a: &Session, b: &Session) -> anyhow::Result<()> {
    scope(a)?;
    scope(b)?;
    ensure!(
        a.id != b.id && a.spec == b.spec,
        "replacement must be a distinct session with identical scope"
    );
    Ok(())
}

impl Input {
    fn new(client: NativeSessionClient) -> anyhow::Result<Self> {
        let session = client.session().context("missing HelloAck")?;
        scope(session)?;
        ensure!(session.id == client.offer().session_id && !client.is_closed());
        let now = Instant::now();
        let end = session
            .created_at
            .checked_add(session.spec.ttl_seconds)
            .context("invalid session lifetime")?;
        let remaining = Duration::from_secs(end)
            .checked_sub(SystemTime::now().duration_since(UNIX_EPOCH)?)
            .context("expired session")?;
        Ok(Self {
            expires: now
                .checked_add(remaining)
                .context("invalid grant deadline")?,
            client,
            assembler: VideoAssembler::new(8 * 1024 * 1024, 4),
            decoder: H264Decoder::new()?,
            first: true,
        })
    }
}

/// A decoded picture, including independent replacement keys already emitted
/// on the previous connection. Only present pictures with `emit` set.
pub struct ReceivedAvc {
    pub picture: DecodedVideoFrame,
    pub sequence: u64,
    pub keyframe: bool,
    pub switched: bool,
    pub emit: bool,
    pub decoded_at: Instant,
    pub decode_time: Duration,
}

/// One active decoder and at most one pending successor. No authority is
/// created here. Drive `recv` under the caller's grant and handoff deadlines.
pub struct AvcHandoff {
    active: Input,
    pending: Option<Input>,
    closing: JoinSet<Result<(), ozma_protocol::ApiError>>,
    last: Option<u64>,
    bytes: u64,
}

impl AvcHandoff {
    pub fn new(client: NativeSessionClient) -> anyhow::Result<Self> {
        Ok(Self {
            active: Input::new(client)?,
            pending: None,
            closing: JoinSet::new(),
            last: None,
            bytes: 0,
        })
    }
    pub fn video_bytes(&self) -> u64 {
        self.bytes
    }

    /// Stage a newly authenticated connection after the initial picture.
    pub fn stage(&mut self, client: NativeSessionClient) -> anyhow::Result<()> {
        while let Some(result) = self.closing.try_join_next() {
            result??;
        }
        ensure!(
            self.pending.is_none() && self.last.is_some() && self.closing.is_empty(),
            "handoff busy"
        );
        ensure!(
            client.publisher_pin == self.active.client.publisher_pin,
            "different publisher certificate"
        );
        compatible(
            self.active.client.session().context("missing incumbent")?,
            client.session().context("missing successor")?,
        )?;
        self.pending = Some(Input::new(client)?);
        Ok(())
    }

    /// Return the next decode. The old transport drains independently after
    /// the first successful successor key. Treat stream errors as terminal.
    pub async fn recv(&mut self) -> anyhow::Result<ReceivedAvc> {
        loop {
            let deadline = self
                .pending
                .as_ref()
                .map_or(self.active.expires, |p| p.expires.min(self.active.expires));
            let (new, event) = tokio::select! {
                _=tokio::time::sleep_until(deadline.into())=>anyhow::bail!("grant expired"),
                e=self.active.client.recv_event()=>(false,e?),
                e=async{self.pending.as_mut().unwrap().client.recv_event().await},if self.pending.is_some()=>(true,e?),
            };
            let packet = match event {
                ClientEvent::SessionUpdated(_) => anyhow::bail!("unexpected scope update"),
                ClientEvent::Session(event) => {
                    let input = if new {
                        self.pending.as_ref().unwrap()
                    } else {
                        &self.active
                    };
                    ensure!(event.session_id() == &input.client.offer().session_id);
                    match event {
                        SessionEvent::StateChanged { state, .. } if state.is_active() => continue,
                        SessionEvent::TrackStarted { .. }
                        | SessionEvent::InputReleased { .. }
                        | SessionEvent::ConsentDecided { approved: true, .. } => continue,
                        _ => anyhow::bail!("handoff session interrupted"),
                    }
                }
                ClientEvent::Media(p) if p.kind == ChannelKind::Video => p,
                ClientEvent::Error { .. }
                | ClientEvent::Bye { .. }
                | ClientEvent::Closed { .. } => anyhow::bail!("handoff connection ended"),
                _ => continue,
            };
            self.bytes = self.bytes.saturating_add(packet.payload.len() as u64);
            let input = if new {
                self.pending.as_mut().unwrap()
            } else {
                &mut self.active
            };
            let Some(frame) = input.assembler.push(&packet.payload)? else {
                continue;
            };
            ensure!(
                !input.first || frame.keyframe,
                "independent first key required"
            );
            let before = Instant::now();
            let picture = input
                .decoder
                .decode(
                    &frame.data,
                    DecodeMeta::new(0, frame.sequence, frame.keyframe),
                )
                .await?
                .context("missing AVC picture")?;
            let decoded_at = Instant::now();
            ensure!(decoded_at < deadline, "grant expired during decode");
            input.first = false;
            if new {
                let mut old = std::mem::replace(&mut self.active, self.pending.take().unwrap());
                self.closing.spawn(async move { old.client.close().await });
            }
            let emit = self.last.is_none_or(|s| frame.sequence > s);
            if emit {
                self.last = Some(frame.sequence);
            }
            return Ok(ReceivedAvc {
                picture,
                sequence: frame.sequence,
                keyframe: frame.keyframe,
                switched: new,
                emit,
                decoded_at,
                decode_time: decoded_at - before,
            });
        }
    }

    pub async fn close(mut self) -> anyhow::Result<()> {
        if let Some(mut p) = self.pending.take() {
            self.closing.spawn(async move { p.client.close().await });
        }
        let result = self.active.client.close().await;
        let mut retired = Vec::new();
        while let Some(r) = self.closing.join_next().await {
            retired.push(r);
        }
        result?;
        for r in retired {
            r??;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_protocol::{ClientId, SessionId, SessionSpec, SessionState, TrackId, TrackSpec};

    fn grant(id: &str) -> Session {
        let mut grant = Session::new(
            SessionId::new(id),
            SessionSpec {
                client_id: ClientId::new("viewer"),
                principal: "fixture".into(),
                tracks: vec![TrackSpec {
                    track_id: TrackId::new("video"),
                    kind: TrackKind::Capture,
                    source_id: Some("display".into()),
                    display: None,
                    format: None,
                    mode: None,
                    hdr: false,
                }],
                audio: Default::default(),
                input: Default::default(),
                privacy: Default::default(),
                transport: Default::default(),
                quality: None,
                ttl_seconds: 60,
            },
            PermissionSet::from_iter([Permission::View]),
            1,
        );
        grant.state = SessionState::Streaming;
        grant
    }

    #[test]
    fn accepts_only_independent_equivalent_grants() {
        let a = grant("a");
        let mut b = grant("b");
        assert!(compatible(&a, &b).is_ok());
        assert!(compatible(&a, &a).is_err());
        b.spec.client_id = ClientId::new("other");
        assert!(compatible(&a, &b).is_err());
        b = grant("b");
        b.spec.principal = "different".into();
        assert!(compatible(&a, &b).is_err());
        b = grant("b");
        b.spec.tracks[0].source_id = Some("other".into());
        assert!(compatible(&a, &b).is_err());
        b = grant("b");
        b.permissions.insert(Permission::Control);
        assert!(compatible(&a, &b).is_err());
        b = grant("b");
        b.state = SessionState::Ended;
        assert!(compatible(&a, &b).is_err());
    }

    #[test]
    fn refuses_ambiguous_publications() {
        let mut a = grant("a");
        a.spec.tracks[0].hdr = true;
        assert!(scope(&a).is_err());
        a.spec.tracks[0].hdr = false;
        a.spec.tracks.push(a.spec.tracks[0].clone());
        assert!(scope(&a).is_err());
        a.spec.tracks.pop();
        a.spec.tracks[0].source_id = None;
        assert!(scope(&a).is_err());
    }
}
