// SPDX-License-Identifier: AGPL-3.0-only
//! Select the session owner once, before admission. Both variants use the
//! same ClientDriver, offered channels, certificate pin and Rust wire codec.
use std::{cell::Cell, collections::VecDeque, future::Future, pin::Pin, rc::Rc};

use bytes::Bytes;
use js_sys::{Array, Uint8Array};
use ozma_client_core::{
    framing::{encode_datagram, encode_reliable, FrameDecoder},
    ChannelTransport,
};
use ozma_protocol::{ApiError, ChannelKind, TransportMode};
use ozma_transport::{ChannelId, ChannelMap, CloseReason, TransportEvent};
use ozma_transport_web::{
    BrowserConnectOptions, BrowserSender, BrowserTransport, WebTransportError as Error,
};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/src/transport_worker.js")]
extern "C" {
    #[wasm_bindgen(js_name = workerRequested)]
    fn requested() -> bool;
    #[wasm_bindgen(catch, js_name = openTransport)]
    async fn open(url: &str, pin: &Uint8Array) -> Result<Bridge, JsValue>;
    type Bridge;
    #[wasm_bindgen(method, getter)]
    fn limit(this: &Bridge) -> usize;
    #[wasm_bindgen(method, getter)]
    fn closed(this: &Bridge) -> bool;
    #[wasm_bindgen(method, getter)]
    fn failed(this: &Bridge) -> bool;
    #[wasm_bindgen(method)]
    fn snapshot(this: &Bridge, target: &JsValue);
    #[wasm_bindgen(method)]
    fn close(this: &Bridge, code: u32, reason: &str);
    #[wasm_bindgen(method)]
    fn revoke(this: &Bridge);
    #[wasm_bindgen(method)]
    fn microphone(this: &Bridge, channel: u8, max: usize) -> JsValue;
    #[wasm_bindgen(method, catch)]
    fn reliable(this: &Bridge, frame: &Uint8Array) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn send(this: &Bridge, packets: &Array, camera: bool) -> Result<(), JsValue>;
    #[wasm_bindgen(method)]
    async fn receive(this: &Bridge) -> Option<Chunk>;
    type Chunk;
    #[wasm_bindgen(method, getter)]
    fn datagram(this: &Chunk) -> bool;
    #[wasm_bindgen(method, getter)]
    fn chunk(this: &Chunk) -> Uint8Array;
}

pub(crate) struct Worker {
    bridge: Bridge,
    map: ChannelMap,
    limit: usize,
    closed: Cell<Option<CloseReason>>,
}

impl Worker {
    fn close(&self, reason: CloseReason) {
        if self.closed.get().is_some() {
            return;
        }
        self.closed.set(Some(reason));
        let code = match reason {
            CloseReason::Normal => 0,
            CloseReason::LocalShutdown => 1,
            CloseReason::PeerClosed => 2,
            CloseReason::Timeout => 3,
            CloseReason::TransportError => 4,
            CloseReason::ProtocolError => 5,
        };
        self.bridge.close(code, reason.as_str());
    }

    fn validate(&self, id: ChannelId, len: usize) -> Result<bool, Error> {
        if self.bridge.closed() {
            return Err(Error::Closed("session ended".into()));
        }
        let desc = self
            .map
            .require(id)
            .map_err(|e| Error::Protocol(e.message))?;
        let max = desc.max_payload as usize;
        if len > max {
            return Err(Error::PayloadTooLarge {
                channel: id.raw(),
                len,
                max,
            });
        }
        Ok(desc.reliable)
    }
}

#[derive(Clone)]
pub(crate) enum Sender {
    Main(BrowserSender),
    Dedicated(Rc<Worker>),
}

impl Sender {
    pub fn channel_for_kind(&self, kind: ChannelKind) -> Option<ChannelId> {
        match self {
            Self::Main(s) => s.channel_for_kind(kind),
            Self::Dedicated(w) => w
                .map
                .iter()
                .find(|d| d.kind == kind)
                .map(|d| ChannelId::new(d.id)),
        }
    }
    pub fn max_datagram_size(&self) -> usize {
        match self {
            Self::Main(s) => s.max_datagram_size(),
            Self::Dedicated(w) => w.limit,
        }
    }
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Main(s) => s.is_closed(),
            Self::Dedicated(w) => w.bridge.closed(),
        }
    }
    pub fn close(&self, reason: CloseReason) {
        match self {
            Self::Main(s) => s.close(reason),
            Self::Dedicated(w) => w.close(reason),
        }
    }
    pub fn snapshot(&self, target: &JsValue) {
        if let Self::Dedicated(w) = self {
            w.bridge.snapshot(target);
        }
    }
    pub fn revoke(&self) {
        if let Self::Dedicated(w) = self {
            w.bridge.revoke();
        }
    }
    pub fn microphone(&self, id: ChannelId) -> JsValue {
        if let Self::Dedicated(w) = self {
            if let Ok(d) = w.map.require(id) {
                if d.kind == ChannelKind::Mic && !d.reliable {
                    return w
                        .bridge
                        .microphone(id.raw(), (d.max_payload as usize).min(w.limit - 1));
                }
            }
        }
        JsValue::NULL
    }
    pub async fn send(&self, id: ChannelId, payload: Bytes) -> Result<(), Error> {
        let w = match self {
            Self::Main(s) => return s.send(id, payload).await,
            Self::Dedicated(w) => w,
        };
        if w.validate(id, payload.len())? {
            let frame = encode_reliable(id, &payload).map_err(|e| Error::Protocol(e.message))?;
            w.bridge
                .reliable(&Uint8Array::from(frame.as_slice()))
                .map_err(|_| Error::Io("posting frame".into()))
        } else {
            self.batch(id, std::iter::once(payload), false).await
        }
    }
    pub fn batch_camera(&self, id: ChannelId) -> bool {
        matches!(self, Self::Dedicated(w) if w.map.require(id).is_ok_and(|d| !d.reliable && d.kind == ChannelKind::Camera))
    }
    pub async fn batch(
        &self,
        id: ChannelId,
        fragments: impl Iterator<Item = Bytes>,
        camera: bool,
    ) -> Result<(), Error> {
        let Self::Dedicated(w) = self else {
            unreachable!()
        };
        let packets = Array::new();
        for fragment in fragments {
            if w.validate(id, fragment.len())? {
                return Err(Error::Protocol("reliable datagram".into()));
            }
            let packet = encode_datagram(id, &fragment, Some(w.limit))
                .map_err(|e| Error::Protocol(e.message))?;
            packets.push(&Uint8Array::from(packet.as_slice()));
        }
        w.bridge
            .send(&packets, camera)
            .await
            .map_err(|_| Error::Io("writing datagrams".into()))
    }
}

pub(crate) enum Transport {
    Main(BrowserTransport),
    Dedicated(Rc<Worker>, FrameDecoder, VecDeque<TransportEvent>),
}

impl Transport {
    pub async fn connect(options: BrowserConnectOptions) -> Result<Self, Error> {
        if !requested() {
            return BrowserTransport::connect(options).await.map(Self::Main);
        }
        if !options.url.starts_with("https://") || options.channel_map.is_empty() {
            return Err(Error::Unsupported(
                "expected HTTPS and negotiated channels".into(),
            ));
        }
        let pin = Uint8Array::from(options.certificate_sha256.as_slice());
        let bridge = open(&options.url, &pin).await.map_err(|_| {
            Error::Connect("Worker WebTransport unavailable or connection rejected".into())
        })?;
        let worker = Worker {
            limit: bridge.limit().min(options.max_payload),
            bridge,
            map: options.channel_map,
            closed: Cell::new(None),
        };
        Ok(Self::Dedicated(
            Rc::new(worker),
            FrameDecoder::new(options.max_payload),
            VecDeque::new(),
        ))
    }
    pub fn sender(&self) -> Sender {
        match self {
            Self::Main(t) => Sender::Main(t.sender()),
            Self::Dedicated(w, ..) => Sender::Dedicated(w.clone()),
        }
    }
    async fn next(&mut self) -> TransportEvent {
        let (w, decoder, queue) = match self {
            Self::Main(t) => return t.recv().await,
            Self::Dedicated(w, decoder, queue) => (w, decoder, queue),
        };
        loop {
            if let Some(reason) = w.closed.get() {
                return TransportEvent::Closed { reason };
            }
            if let Some(event) = queue.pop_front() {
                return event;
            }
            let Some(chunk) = w.bridge.receive().await else {
                if w.closed.get().is_none() {
                    if w.bridge.failed() {
                        w.close(CloseReason::TransportError);
                        return TransportEvent::Error {
                            error: Error::Io("Worker transport failed".into()).into(),
                        };
                    }
                    w.close(CloseReason::PeerClosed);
                }
                continue;
            };
            let bytes = chunk.chunk().to_vec();
            if chunk.datagram() {
                return match FrameDecoder::decode_datagram(&bytes) {
                    Ok((channel, payload)) => TransportEvent::Datagram { channel, payload },
                    Err(error) => TransportEvent::Error { error },
                };
            }
            match decoder.push(&bytes) {
                Ok(frames) => queue.extend(
                    frames
                        .into_iter()
                        .map(|(channel, payload)| TransportEvent::Payload { channel, payload }),
                ),
                Err(error) => {
                    w.close(CloseReason::ProtocolError);
                    return TransportEvent::Error { error };
                }
            }
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        // Includes rejected Hello and driver setup failures.
        if let Self::Dedicated(w, ..) = self {
            w.close(CloseReason::LocalShutdown);
        }
    }
}

// ChannelTransport uses async_trait(?Send). Spell out its boxed futures here
// so the facade doesn't require a separate proc-macro dependency.
type Local<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;
impl ChannelTransport for Transport {
    fn mode(&self) -> TransportMode {
        TransportMode::Quic
    }
    fn channel_map(&self) -> &ChannelMap {
        match self {
            Self::Main(t) => t.channel_map(),
            Self::Dedicated(w, ..) => &w.map,
        }
    }
    fn send<'a, 'f>(&'a self, id: ChannelId, payload: Bytes) -> Local<'f, Result<(), ApiError>>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async move { self.sender().send(id, payload).await.map_err(Into::into) })
    }
    fn recv<'a, 'f>(&'a mut self) -> Local<'f, TransportEvent>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(self.next())
    }
    fn close_with_reason<'a, 'f>(&'a self, reason: CloseReason) -> Local<'f, Result<(), ApiError>>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            self.sender().close(reason);
            Ok(())
        })
    }
}
