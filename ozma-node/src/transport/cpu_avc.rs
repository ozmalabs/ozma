// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Isolate synchronous OpenH264 from the tasks publishing and capturing video.
use async_trait::async_trait;
use ozma_encode::H264SoftwareEncoder;
use ozma_media::{EncodedFrame, Encoder, Frame, FrameFormat, MediaError};
use ozma_protocol::MediaFormat;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::sync::{mpsc, oneshot, Semaphore};

type Reply = oneshot::Sender<Result<EncodedFrame, MediaError>>;
static SLOTS: Semaphore = Semaphore::const_new(2);

struct Active(Arc<AtomicU64>);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) struct Worker {
    id: String,
    input: FrameFormat,
    output: MediaFormat,
    refresh: bool,
    jobs: mpsc::Sender<(Frame, bool, Reply)>,
}

impl Worker {
    pub(super) fn start(
        cpu: H264SoftwareEncoder,
        live: Arc<AtomicU64>,
    ) -> Result<Self, MediaError> {
        let permit = SLOTS
            .try_acquire()
            .map_err(|_| MediaError::encode(cpu.id(), "CPU worker limit"))?;
        let (jobs, mut rx) = mpsc::channel::<(Frame, bool, Reply)>(1);
        let worker = Self {
            id: cpu.id().into(),
            input: cpu.input_format(),
            output: cpu.output_format(),
            refresh: false,
            jobs,
        };
        let runtime = tokio::runtime::Handle::current();
        live.fetch_add(1, Ordering::AcqRel);
        let active = Active(live);
        std::thread::Builder::new()
            .name("avc-encode".into())
            .spawn(move || {
                let _permit = permit;
                let _active = active;
                let mut cpu = cpu;
                while let Some((frame, refresh, reply)) = rx.blocking_recv() {
                    if reply.is_closed() {
                        break;
                    }
                    let result = runtime.block_on(async {
                        if refresh {
                            cpu.request_keyframe().await?;
                        }
                        cpu.encode(frame).await
                    });
                    if reply.send(result).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| MediaError::encode(&worker.id, e.to_string()))?;
        Ok(worker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounded_workers_preserve_refresh_and_release_on_drop() {
        let input = FrameFormat::rgb24(64, 48);
        let format = MediaFormat::new(ozma_protocol::Codec::H264, 64, 48, 60, 2000);
        let live = Arc::new(AtomicU64::new(0));
        let start = || {
            Worker::start(
                H264SoftwareEncoder::new(input, format.clone()).unwrap(),
                live.clone(),
            )
        };
        let mut worker = start().unwrap();
        let unused = start().unwrap();
        assert!(start().is_err());
        assert_eq!(live.load(Ordering::Acquire), 2);
        drop(unused);
        for seq in 4..7 {
            if seq == 6 {
                worker.request_keyframe().await.unwrap();
            }
            let frame =
                Frame::with_data(input, seq * 16667, seq, false, vec![100; 64 * 48 * 3]).unwrap();
            let unit = worker.encode(frame).await.unwrap();
            assert_eq!(unit.sequence(), seq);
            assert_eq!(unit.pts_micros(), seq * 16667);
            if seq != 5 {
                assert!(unit.is_keyframe());
            }
        }
        drop(worker);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while live.load(Ordering::Acquire) != 0 || SLOTS.available_permits() != 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

#[async_trait]
impl Encoder for Worker {
    fn id(&self) -> &str {
        &self.id
    }
    fn input_format(&self) -> FrameFormat {
        self.input
    }
    fn output_format(&self) -> MediaFormat {
        self.output.clone()
    }
    async fn request_keyframe(&mut self) -> Result<(), MediaError> {
        self.refresh = true;
        Ok(())
    }
    async fn encode(&mut self, frame: Frame) -> Result<EncodedFrame, MediaError> {
        let (tx, rx) = oneshot::channel();
        self.jobs
            .try_send((frame, self.refresh, tx))
            .map_err(|_| MediaError::encode(&self.id, "CPU worker unavailable"))?;
        self.refresh = false;
        rx.await
            .map_err(|_| MediaError::encode(&self.id, "CPU worker stopped"))?
    }
}
