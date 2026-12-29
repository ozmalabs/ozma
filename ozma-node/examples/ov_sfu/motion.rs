// SPDX-License-Identifier: AGPL-3.0-only
//! Synthetic OVT1 publication over a persistent per-viewer socket. Acknowledgement
//! controls future delta eligibility only; every connection starts with a seed.
use super::*;
use ozma_video::{
    output_cache::{Error, Grant, Key, OutputCache},
    temporal::{self, Authority, Reference},
};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const W: usize = 320;
const H: usize = 192;
const SIZE: usize = W * H * 4;
const DOMAIN: [u8; 32] = [42; 32];

fn image(sequence: u64) -> Vec<u8> {
    let mut rgba = vec![0; SIZE];
    for (index, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = index % W;
        let y = index / W + sequence as usize * 4;
        *pixel = [(x ^ y) as u8, (y * 3) as u8, (x * 7 + y) as u8, 255];
    }
    rgba
}

struct State {
    cache: OutputCache,
    hits: u64,
    prepared: u64,
    seeds: u64,
    bytes: u64,
}
pub(super) struct Worker(Mutex<State>);
impl Worker {
    pub(super) fn new() -> Self {
        Self(Mutex::new(State {
            cache: OutputCache::new(32, 4 << 20).unwrap(),
            hits: 0,
            prepared: 0,
            seeds: 0,
            bytes: 0,
        }))
    }
    pub(super) async fn stats(&self) -> serde_json::Value {
        let s = self.0.lock().await;
        json!({"hits":s.hits,"prepared":s.prepared,"seeds":s.seeds,"bytes":s.bytes,"resident":s.cache.resident_bytes()})
    }
    async fn packet(&self, link: &Link, viewer: u64, seq: u64, delta: bool) -> Option<Arc<[u8]>> {
        let mut state = self.0.lock().await;
        // This generator is deterministic: version, geometry and sequence
        // identify both the immutable input and its previous picture.
        let digest = Sha256::digest(seq.to_be_bytes()).into();
        let key = Key::new(
            DOMAIN,
            digest,
            if delta {
                "scroll-v1:ovt1"
            } else {
                "scroll-v1:seed"
            },
            "rgba8:320x192:epoch1:rev1",
        )
        .ok()?;
        let expires_at = Instant::now() + Duration::from_secs(2);
        let auth = |v: u64, _: &Key| {
            (v == viewer && link.live()).then_some(Grant {
                domain: DOMAIN,
                generation: 1,
                expires_at,
            })
        };
        let ticket = state
            .cache
            .get_or_compute(viewer, &key, auth, || {
                let frame = image(seq);
                let mut out = Vec::with_capacity(41);
                out.push(u8::from(delta));
                out.extend(seq.to_be_bytes());
                out.extend(Sha256::digest(&frame));
                if delta {
                    let old = image(seq - 1);
                    let reference = Reference {
                        width: W as u16,
                        height: H as u16,
                        epoch: 1,
                        revision: 1,
                        sequence: seq - 1,
                        rgba: &old,
                    };
                    // This is the generator's own verified predecessor. A
                    // receiver may still discard this speculative dependency.
                    let grant = Authority {
                        epoch: 1,
                        revision: 1,
                        confirmed: Some(seq - 1),
                        next: seq,
                        allowed: true,
                    };
                    out.extend(
                        temporal::encode(reference, grant, &frame, SIZE + 512)
                            .map_err(|_| Error::Compute)?
                            .ok_or(Error::Compute)?,
                    );
                } else {
                    out.extend(frame);
                }
                Ok(out)
            })
            .ok()?;
        let packet = state.cache.dispatch(viewer, &ticket, auth).ok()?;
        state.hits += u64::from(ticket.hit());
        state.prepared += u64::from(!ticket.hit());
        state.seeds += u64::from(!delta);
        Some(packet)
    }
}

#[derive(Deserialize)]
pub(super) struct MotionAccess {
    token: String,
    window: Option<u8>,
    adaptive: Option<bool>,
    anchor: Option<u8>,
}

pub(super) async fn connect(
    axum::extract::State(room): axum::extract::State<Arc<Room>>,
    Path(who): Path<String>,
    Query(access): Query<MotionAccess>,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    let (viewer, link) = match who.as_str() {
        "gallery" => (1, room.motion_gallery.clone()),
        "red" => (2, room.motion_red.clone()),
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if !room.authorized(&link, &access.token) {
        return Err(StatusCode::FORBIDDEN);
    }
    let maximum = access.window.unwrap_or(1);
    let adaptive = access.adaptive.unwrap_or(false);
    let anchor = access.anchor.unwrap_or(0);
    if !(1..=8).contains(&maximum) || anchor > 8 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let slot = link
        .active
        .clone()
        .try_lock_owned()
        .map_err(|_| StatusCode::CONFLICT)?;
    let ws = ws.max_message_size(41).max_frame_size(41);
    Ok(ws.on_upgrade(move |mut socket| async move {
        let _slot = slot;
        let mut seq = 1u64;
        let mut confirmed = false;
        let mut receiver_cap=maximum;
        let mut controller=ozma_video::window::Window::new(maximum);
        loop {
            let window=if adaptive {
                // Keep the fixture's revocation barriers at multiples of 24.
                controller.size().min(receiver_cap).min(24-((seq-1)%24) as u8)
            } else {maximum};
            let exchange = async {
                let mut expected = [0;40];
                for index in 0..window {
                    let delta = (confirmed || index > 0) && !(anchor>0 && seq.is_multiple_of(anchor as u64));
                    let packet = room.motion.packet(&link,viewer,seq,delta).await?;
                    if !link.live() { return None; }
                    expected.copy_from_slice(&packet[1..41]);
                    let mut bytes=packet.len();
                    let flags=if adaptive {0x80 | ((window-index-1)<<4)} else {0};
                    if seq==1 {
                        use ozma_video::progressive::{Compression,StreamEncoder,STREAM_OVERHEAD};
                        let mut encoder=StreamEncoder::new(W as u32,H as u32,&packet[41..],SIZE+STREAM_OVERHEAD).ok()?;
                        let mut header=packet[..41].to_vec();
                        header[0]=3|flags;
                        header.extend(encoder.header());
                        bytes=header.len();
                        socket.send(Message::Binary(header)).await.ok()?;
                        while let Some(op)=encoder.next_pass(Compression::Rle).ok()? {
                            if !link.live(){return None;}
                            bytes+=op.len();
                            socket.send(Message::Binary(op.to_vec())).await.ok()?;
                        }
                    } else {
                        let mut out=packet.to_vec();
                        out[0]|=flags;
                        socket.send(Message::Binary(out)).await.ok()?;
                    }
                    room.motion.0.lock().await.bytes+=bytes as u64;
                    seq=seq.checked_add(1)?;
                }
                let sent=Instant::now();
                match socket.recv().await?.ok()? {
                    Message::Binary(ack) if ack.len()==40+usize::from(adaptive) && ack[..8]==expected[..8] => {
                        if adaptive {
                            if !(1..=maximum).contains(&ack[40]){return None;}
                            receiver_cap=ack[40];
                        }
                        Some((ack[..40]==expected,sent.elapsed().as_millis() as u64))
                    },
                    _=>None,
                }
            };
            let (ok,feedback_ms)=tokio::select!{ biased;
                _=link.revoked.cancelled()=>break,
                result=tokio::time::timeout(Duration::from_secs(5),exchange)=>match result{Ok(Some(a))=>a,_=>break},
            };
            confirmed=ok;
            if adaptive {controller.observe(feedback_ms,ok);}
        }
    }))
}
