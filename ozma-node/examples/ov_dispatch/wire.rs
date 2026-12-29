// SPDX-License-Identifier: AGPL-3.0-only
use anyhow::{ensure, Context, Result};
use ozma_client::VideoAssembler;
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_protocol::media::VideoFragmentHeader;
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, QuicTransport, SessionTransport,
    TransportEvent,
};
use ozma_video::publications::Unit;

pub struct Peer {
    _listener: QuicServer,
    sender: QuicTransport,
    receiver: QuicTransport,
    decoder: H264Decoder,
    assembler: VideoAssembler,
    pub decoded: Vec<u64>,
    pub sent_bytes: usize,
}

impl Peer {
    pub async fn new() -> Result<Self> {
        // Each locally provisioned viewer has its own ephemeral certificate.
        let listener = QuicServer::bind("127.0.0.1:0".parse()?)?;
        let nonce = rand::random::<[u8; 32]>();
        // QUIC exposes the control stream to accept() on its first write.
        let client = async {
            let sender = QuicClient::connect_with_config(
                listener.local_addr()?,
                "localhost",
                listener.certificate_der(),
                QuicConfig::default(),
                ChannelMap::default_session(),
            )
            .await?;
            sender
                .send(ChannelId::CONTROL, nonce.to_vec().into())
                .await?;
            Ok::<_, anyhow::Error>(sender)
        };
        let (sender, mut receiver) =
            tokio::try_join!(client, async { Ok(listener.accept().await?) })?;
        ensure!(
            matches!(receiver.recv().await, TransportEvent::Payload { channel: ChannelId::CONTROL, payload } if payload[..] == nonce)
        );
        Ok(Self {
            _listener: listener,
            sender,
            receiver,
            decoder: H264Decoder::new()?,
            assembler: VideoAssembler::new(1 << 20, 4),
            decoded: vec![],
            sent_bytes: 0,
        })
    }

    pub async fn send(&mut self, unit: &Unit, permitted: impl Fn() -> bool) -> Result<bool> {
        let count = u16::try_from(unit.payload.len().div_ceil(1000))?;
        for (i, bytes) in unit.payload.chunks(1000).enumerate() {
            let header = VideoFragmentHeader::new(
                unit.references.is_empty(),
                0,
                unit.sequence,
                i as u16,
                count,
            );
            let packet = header.encode_into(bytes);
            if !permitted() {
                return Ok(false);
            }
            self.sender.send(ChannelId::VIDEO, packet.into()).await?;
            self.sent_bytes += bytes.len();
        }
        Ok(true)
    }

    pub async fn receive(&mut self, unit: &Unit, discard: bool) -> Result<Vec<u8>> {
        let frame = loop {
            let TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } = self.receiver.recv().await
            else {
                anyhow::bail!("expected video")
            };
            if let Some(frame) = self.assembler.push(&payload)? {
                break frame;
            }
        };
        let seq = frame.sequence;
        ensure!(
            seq == unit.sequence
                && frame.track_id == 0
                && frame.keyframe == unit.references.is_empty()
                && frame.data == unit.payload.as_ref()
        );
        // Inject a receiver-side discard before decode, then reset prediction.
        let y = if discard {
            self.decoder = H264Decoder::new()?;
            vec![]
        } else {
            let meta = DecodeMeta::new(seq * 33333, seq, frame.keyframe);
            let y = self
                .decoder
                .decode(&frame.data, meta)
                .await?
                .context("missing picture")?
                .yuv
                .y;
            ensure!(
                y.len() == 160 * 96
                    && y[16 * 160 + seq as usize * 8 + 16] > 150
                    && y[80 * 160] < 100
            );
            self.decoded.push(seq);
            y
        };
        let mut ack = seq.to_be_bytes().to_vec();
        ack.push(u8::from(!y.is_empty()));
        self.receiver.send(ChannelId::CONTROL, ack.into()).await?;
        Ok(y)
    }

    pub async fn feedback(&mut self, seq: u64) -> Result<bool> {
        let TransportEvent::Payload {
            channel: ChannelId::CONTROL,
            payload,
        } = self.sender.recv().await
        else {
            anyhow::bail!("expected feedback")
        };
        ensure!(payload.len() == 9 && payload[..8] == seq.to_be_bytes() && payload[8] <= 1);
        Ok(payload[8] == 1)
    }
}
