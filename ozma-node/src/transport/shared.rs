// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One bounded AVC fanout per compatible policy on an explicitly selected X11 source.
use super::*;
use ozma_encode::software::{ConversionCounts, SharedI420};
use ozma_media::pipeline::Refresh;
use ozma_media::EncodedFrame;
use ozma_protocol::{PermissionSet, Session, SessionSpec, TrackKind};
use ozma_video::join::{Admission, Decision, Sample};
use ozma_video::operations::{Graph, Lease};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex as SyncMutex;
use std::sync::Weak;
use std::time::Instant as Clock;
use tokio::sync::Mutex;
pub(crate) mod load;

/// Sequence, seven local timestamps, optional CPU and runnable-wait nanoseconds.
pub type ReadTrace = (u64, [Clock; 7], Option<[u64; 2]>);

pub(crate) struct Registry {
    pub(super) incremental: Option<(
        u64,
        tokio::sync::mpsc::Sender<ozma_encode::software::ConversionEvent>,
    )>,
    damage: Option<tokio::sync::mpsc::Sender<(u64, u64, &'static str)>>,
    prefer_bgra: bool,
    bgra_sources: AtomicU64,
    pub(super) extended_hold: bool,
    pub(super) stages: Arc<Stages>,
    pub(super) isolate_cpu: bool,
    pub(super) cpu_live: Arc<AtomicU64>,
    pub(super) cpu_starts: AtomicU64,
    pub(super) overlap_capture: bool,
    pub(super) overlap_count: Arc<AtomicU64>,
    #[cfg(feature = "resident-nvenc")]
    pub(super) fault: Option<u32>,
    #[cfg(feature = "resident-nvenc")]
    pub(super) auto: Option<(u8, tokio::sync::mpsc::Sender<ProviderEvent>)>,
    pub(super) provider: Option<ozma_encode::registry::AvcProvider>,
    updates: Option<tokio::sync::watch::Receiver<Clock>>,
    timing: Option<tokio::sync::mpsc::Sender<AvcTiming>>,
    observations: Option<tokio::sync::mpsc::Sender<(u64, Clock, Clock)>>,
    phases: Option<tokio::sync::mpsc::Sender<ReadTrace>>,
    work: Arc<Work>,
    pub(crate) graph: Arc<Graph>,
    source: String,
    entries: Mutex<Vec<Entry>>,
    starts: AtomicU64,
    live: Arc<AtomicU64>,
    captures: AtomicU64,
    live_captures: Arc<AtomicU64>,
    pub(crate) conversions: Arc<ConversionCounts>,
    pub(crate) reuse_conversion: bool,
    pub(crate) parallel_start: bool,
    pub(crate) immediate_join: bool,
    pub(crate) admission: Option<SyncMutex<Admission>>,
    pub(crate) monitor: Option<load::Monitor>,
}

#[derive(Default)]
pub(super) struct Stages {
    raw_lag: AtomicU64,
    before_fence: AtomicU64,
    pub(super) received: AtomicU64,
    pub(super) held: AtomicU64,
    pub(super) rejected: AtomicU64,
    finished: SyncMutex<PipelineTotals>,
}

#[derive(Default)]
struct PipelineTotals {
    pipelines: u64,
    admitted: u64,
    encoded: u64,
    input_full: u64,
    output_full: u64,
    dependent_drops: u64,
}

// Count actual stage boundaries, independently of the number of graph snapshots
// or receivers present at the time. No per-picture history or retained payloads.
#[derive(Default)]
struct Work {
    resident_joins: AtomicU64,
    captures: AtomicU64,
    outputs: AtomicU64,
    output_bytes: AtomicU64,
    keys: AtomicU64,
    dequeues: AtomicU64,
    dequeue_bytes: AtomicU64,
    requests: AtomicU64,
    lagged: AtomicU64,
}

/// Cumulative shared X11 work since pool creation. Fields are sampled independently.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SharedVideoWork {
    /// Admissions to a live encoder, before first-picture delivery.
    pub resident_joins: u64,
    pub capture_frames: u64,
    pub encoder_outputs: u64,
    pub encoder_bytes: u64,
    pub keyframes: u64,
    /// Accepted by a delivery feed, before packetization and per-fragment grants.
    pub viewer_frames: u64,
    pub viewer_bytes: u64,
    /// Explicit viewer requests, before encoder-side coalescing.
    pub refresh_requests: u64,
    pub lag_events: u64,
}

/// Optional monotonic timing events. Sequence numbers belong to the source;
/// encoder identifiers distinguish simultaneous representations.
#[derive(Debug, Clone, Copy)]
pub enum AvcTiming {
    Join {
        encoder: u64,
        minimum: u64,
        at: Clock,
    },
    Key {
        encoder: u64,
        sequence: u64,
        at: Clock,
    },
}

impl SessionBackend {
    /// One private I420 baseline per eligible encoder, in addition to the
    /// capture history. Shared conversion cache users retain their old path.
    pub fn with_incremental_i420(
        mut self,
        source: &str,
        bytes_per_encoder: u64,
        events: tokio::sync::mpsc::Sender<ozma_encode::software::ConversionEvent>,
    ) -> Result<Self, ApiError> {
        let pool = self
            .shared_avc
            .as_mut()
            .filter(|p| p.source == source && p.damage.is_some() && bytes_per_encoder >= 3_110_400)
            .ok_or_else(|| {
                ApiError::invalid(
                    "Incremental I420 requires damage capture and one full conversion allowance",
                )
            })?;
        pool.incremental = Some((bytes_per_encoder, events));
        Ok(self)
    }
    /// Opt in for a trusted local XDamage source, with explicit retained
    /// history allowance for one 1080p BGRX reply per active source.
    pub fn with_x11_damage(
        mut self,
        source: &str,
        bytes_per_source: u64,
        trace: tokio::sync::mpsc::Sender<(u64, u64, &'static str)>,
    ) -> Result<Self, ApiError> {
        let pool = self
            .shared_avc
            .as_mut()
            .filter(|p| {
                p.source == source && p.prefer_bgra && bytes_per_source >= 1920 * 1080 * 4 + 32
            })
            .ok_or_else(|| {
                ApiError::invalid("Damage reads require direct BGRA and a full history allowance")
            })?;
        pool.damage = Some(trace);
        Ok(self)
    }
    /// Opt in for a named software-only shared pool. Other provider layouts
    /// and sources declining the request keep their original format.
    pub fn with_direct_x11_bgra(mut self, source: &str) -> Result<Self, ApiError> {
        let pool = self
            .shared_avc
            .as_mut()
            .filter(|p| {
                p.source == source
                    && matches!(
                        p.provider,
                        Some(ozma_encode::registry::AvcProvider::Software)
                    )
            })
            .ok_or_else(|| ApiError::invalid("Direct BGRA requires a named software AVC pool"))?;
        #[cfg(feature = "resident-nvenc")]
        if pool.auto.is_some() {
            return Err(ApiError::invalid("Adaptive AVC requires RGB24"));
        }
        pool.prefer_bgra = true;
        Ok(self)
    }
    /// Number of capture sources that accepted the opaque BGRA layout.
    pub fn direct_bgra_sources(&self) -> u64 {
        self.shared_avc
            .as_ref()
            .map_or(0, |p| p.bgra_sources.load(Ordering::Relaxed))
    }
    /// Allow the initial nine-millisecond hold throughout a shared 60 Hz stream.
    pub fn with_extended_avc_hold(mut self) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.extended_hold = true;
        }
        self
    }
    /// Experimental isolation for shared software AVC; two workers per process.
    pub fn with_isolated_cpu_avc(mut self) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.isolate_cpu = true;
        }
        self
    }
    /// Number of isolated CPU workers started and currently active in this pool.
    pub fn avc_cpu_workers(&self) -> (u64, u64) {
        self.shared_avc.as_ref().map_or((0, 0), |p| {
            (
                p.cpu_starts.load(Ordering::Acquire),
                p.cpu_live.load(Ordering::Acquire),
            )
        })
    }
    /// First pictures successfully returned by the overlapping AVC worker.
    pub fn avc_overlap_count(&self) -> u64 {
        self.shared_avc
            .as_ref()
            .map_or(0, |p| p.overlap_count.load(Ordering::Relaxed))
    }
    /// Experimental: initialize one software AVC instance alongside the first X11 read.
    pub fn with_avc_capture_overlap(mut self) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.overlap_capture = true;
        }
        self
    }
    /// Local qualification only: inject one encode error after successful GPU pictures.
    #[cfg(feature = "resident-nvenc")]
    pub fn with_adaptive_test_failure(
        mut self,
        after: std::num::NonZeroU32,
    ) -> Result<Self, ApiError> {
        let pool = self
            .shared_avc
            .as_mut()
            .filter(|p| p.auto.is_some())
            .ok_or_else(|| ApiError::invalid("Automatic AVC required"))?;
        pool.fault = Some(after.get());
        Ok(self)
    }
    /// Experimental 1080p60/2 Mbps SDR AVC: keep CPU startup and request a
    /// single isolated NVENC trial after first output. No general GPU discovery.
    #[cfg(feature = "resident-nvenc")]
    pub fn with_adaptive_avc(
        mut self,
        source: &str,
        ordinal: u8,
        events: tokio::sync::mpsc::Sender<ProviderEvent>,
    ) -> Result<Self, ApiError> {
        let pool = self
            .shared_avc
            .as_mut()
            .filter(|p| p.source == source && p.provider.is_none())
            .ok_or_else(|| {
                ApiError::invalid("Adaptive AVC requires a matching pool without a forced provider")
            })?;
        pool.provider = Some(ozma_encode::registry::AvcProvider::Software);
        pool.auto = Some((ordinal, events));
        Ok(self)
    }
    /// Explicit local qualification override. Applies only to the named shared
    /// X11 pool. The regular capability and quality ceilings remain in force.
    pub fn with_shared_avc_provider(
        mut self,
        source: &str,
        provider: ozma_encode::registry::AvcProvider,
    ) -> Result<Self, ApiError> {
        let pool = self
            .shared_avc
            .as_mut()
            .filter(|p| p.source == source)
            .ok_or_else(|| ApiError::invalid("AVC provider requires matching shared X11 source"))?;
        #[cfg(feature = "resident-nvenc")]
        if pool.auto.is_some() {
            return Err(ApiError::invalid("Adaptive AVC already configured"));
        }
        pool.provider = Some(provider);
        Ok(self)
    }
    /// Attach local update hints for this registry's single named X11 source.
    pub fn with_x11_updates(
        mut self,
        source: &str,
        updates: tokio::sync::watch::Receiver<Clock>,
    ) -> Result<Self, ApiError> {
        let pool = self
            .shared_avc
            .as_mut()
            .filter(|p| p.source == source)
            .ok_or_else(|| {
                ApiError::invalid("Update hints require the configured shared X11 source")
            })?;
        pool.updates = Some(updates);
        Ok(self)
    }
    /// Instrument admitted live joins and keyframes without blocking delivery.
    pub fn with_avc_timing(mut self, sink: tokio::sync::mpsc::Sender<AvcTiming>) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.timing = Some(sink);
        }
        self
    }
    /// Optional nonblocking local telemetry for a single shared X11 source.
    /// Samples are sequence, read dispatch and completion; a full channel
    /// drops telemetry, never a picture. No pixel data leaves the pool.
    pub fn with_x11_read_times(
        mut self,
        sink: tokio::sync::mpsc::Sender<(u64, Clock, Clock)>,
    ) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.observations = Some(sink);
        }
        self
    }

    pub fn shared_video_work(&self) -> SharedVideoWork {
        self.shared_avc
            .as_ref()
            .map_or_else(Default::default, |p| p.work.snapshot())
    }

    /// Bounded, nonblocking native read trace including dispatch and return.
    pub fn with_x11_read_phases(mut self, sink: tokio::sync::mpsc::Sender<ReadTrace>) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.phases = Some(sink);
        }
        self
    }

    /// Per-reader counters summed across the pool. Queue counts are final only
    /// for successfully drained pipelines. A capture can feed several readers.
    pub fn shared_avc_stages(&self) -> Option<serde_json::Value> {
        let stages = &self.shared_avc.as_ref()?.stages;
        let totals = stages.finished.lock().unwrap();
        Some(serde_json::json!({
            "raw_lag":stages.raw_lag.load(Ordering::Relaxed),
            "before_fence":stages.before_fence.load(Ordering::Relaxed),
            "received":stages.received.load(Ordering::Relaxed),
            "held":stages.held.load(Ordering::Relaxed),
            "rejected":stages.rejected.load(Ordering::Relaxed),
            "pipelines":totals.pipelines,"admitted":totals.admitted,"encoded":totals.encoded,
            "input_full":totals.input_full,"output_full":totals.output_full,"dependent_drops":totals.dependent_drops
        }))
    }
}

impl Work {
    fn snapshot(&self) -> SharedVideoWork {
        SharedVideoWork {
            resident_joins: self.resident_joins.load(Ordering::Relaxed),
            capture_frames: self.captures.load(Ordering::Relaxed),
            encoder_outputs: self.outputs.load(Ordering::Relaxed),
            encoder_bytes: self.output_bytes.load(Ordering::Relaxed),
            keyframes: self.keys.load(Ordering::Relaxed),
            viewer_frames: self.dequeues.load(Ordering::Relaxed),
            viewer_bytes: self.dequeue_bytes.load(Ordering::Relaxed),
            refresh_requests: self.requests.load(Ordering::Relaxed),
            lag_events: self.lagged.load(Ordering::Relaxed),
        }
    }

    fn output(&self, frame: &EncodedFrame) {
        self.outputs.fetch_add(1, Ordering::Relaxed);
        self.output_bytes
            .fetch_add(frame.data().len() as u64, Ordering::Relaxed);
        if frame.is_keyframe() {
            self.keys.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct Delivery {
    lease: Arc<Lease>,
    work: Arc<Work>,
    backend: Weak<SessionBackend>,
    session: SessionId,
    client: ClientId,
}

impl Delivery {
    fn new(
        backend: &Arc<SessionBackend>,
        session: &Session,
        lease: Arc<Lease>,
        work: Arc<Work>,
    ) -> Self {
        Self {
            lease,
            work,
            backend: Arc::downgrade(backend),
            session: session.id.clone(),
            client: session.spec.client_id.clone(),
        }
    }

    fn allowed(&self) -> bool {
        self.backend
            .upgrade()
            .is_some_and(|b| b.manager().allows_video(&self.session, &self.client))
    }
}

struct Entry {
    limits: AvcLimits,
    sample: Arc<SyncMutex<Option<Sample>>>,
    encoder: Weak<Lease>,
    conversion: Weak<HostConversion>,
    spec: SessionSpec,
    frames: broadcast::WeakSender<EncodedFrame>,
    refresh: Refresh,
    raw: RawFeed,
}

struct HostConversion {
    cache: Option<Arc<SharedI420>>,
    lease: Arc<Lease>,
}

#[derive(Clone)]
struct RawFeed {
    full_read: Option<Arc<SyncMutex<bool>>>,
    last_extra: Arc<AtomicU64>,
    reads: Option<Arc<SyncMutex<ReadTimes>>>,
    join: Option<(tokio::sync::mpsc::Sender<u64>, broadcast::WeakSender<Frame>)>,
    capture: Weak<Lease>,
    format: FrameFormat,
    frames: broadcast::WeakSender<Frame>,
    acquisition: Arc<AtomicU64>,
}

// The encoder can lag capture. Never attribute a delayed output to a newer read.
#[derive(Default)]
struct ReadTimes([Option<(u64, Clock)>; 8]);
impl ReadTimes {
    fn record(&mut self, seq: u64, start: Option<Clock>) {
        self.0[seq as usize % 8] = start.map(|t| (seq, t));
    }
    fn sample(&self, seq: u64, completed: Clock) -> Option<Sample> {
        let (id, start) = self.0[seq as usize % 8]?;
        if id != seq {
            return None;
        }
        Some(Sample {
            completed,
            age: completed.checked_duration_since(start)?,
        })
    }
}

struct RawReader {
    stages: Option<Arc<Stages>>,
    first: Option<broadcast::Receiver<Frame>>,
    id: String,
    format: FrameFormat,
    frames: broadcast::Receiver<Frame>,
    minimum: u64,
}

#[async_trait]
impl CaptureSource for RawReader {
    fn id(&self) -> &str {
        &self.id
    }
    fn format(&self) -> FrameFormat {
        self.format
    }
    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        loop {
            let next = if let Some(first) = self.first.as_mut() {
                tokio::select! {
                    biased;
                    result=first.recv()=>{
                        self.first=None;
                        match result {Ok(frame)=>Ok(frame),Err(_)=>continue}
                    },
                    result=self.frames.recv()=>result,
                }
            } else {
                self.frames.recv().await
            };
            match next {
                Ok(frame) if frame.sequence() >= self.minimum => {
                    self.first = None;
                    return Ok(frame);
                }
                Ok(_) => {
                    if let Some(s) = &self.stages {
                        s.before_fence.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    if let Some(s) = &self.stages {
                        s.raw_lag.fetch_add(n, Ordering::Relaxed);
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return Err(MediaError::EndOfStream),
            }
        }
    }
}

fn same_capture(a: &SessionSpec, b: &SessionSpec) -> bool {
    let mut key = b.clone();
    key.quality = a.quality;
    compatible(a, &key)
}

// Snapshot what was actually requested of this encoder. Recomputing limits
// for an old session after a budget change could misidentify a live stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AvcLimits {
    fps: u32,
    kbps: u32,
}

impl AvcLimits {
    fn resolve(backend: &SessionBackend, spec: &SessionSpec) -> Self {
        Self {
            fps: backend.effective_max_fps(spec),
            kbps: backend.effective_max_bitrate_kbps(spec).0,
        }
    }

    fn accepts(self, original: &SessionSpec, requested: Self, viewer: &SessionSpec) -> bool {
        self == requested && same_capture(original, viewer)
    }
}

impl RawFeed {
    fn admission_fence(&self) -> u64 {
        // Dispatch advances the sequence under this same lock. If a read
        // already started, the request applies to the following acquisition.
        let mut full = self
            .full_read
            .as_ref()
            .map(|request| request.lock().unwrap());
        let minimum = self.acquisition.load(Ordering::SeqCst);
        if let Some(flag) = full.as_mut().filter(|_| minimum != u64::MAX) {
            **flag = true;
        }
        minimum
    }
    fn subscribe(&self, source: &str) -> Option<RawReader> {
        let tx = self.frames.upgrade()?;
        let frames = tx.subscribe();
        let first = self
            .join
            .as_ref()
            .and_then(|(_, extra)| extra.upgrade())
            .map(|tx| tx.subscribe());
        let minimum = self.admission_fence();
        if tx.receiver_count() == 1 || minimum == u64::MAX {
            return None;
        }
        Some(RawReader {
            stages: None,
            first,
            id: source.to_owned(),
            format: self.format,
            frames,
            minimum,
        })
    }
}

fn compatible(a: &SessionSpec, b: &SessionSpec) -> bool {
    let mut key = b.clone();
    key.client_id = a.client_id.clone();
    key == *a
}

impl Registry {
    pub(crate) fn new(source: &str) -> Self {
        Self {
            // No measured CPU win yet. Retention requires an explicit budget.
            graph: Graph::new(0),
            observations: None,
            phases: None,
            updates: None,
            provider: None,
            #[cfg(feature = "resident-nvenc")]
            auto: None,
            #[cfg(feature = "resident-nvenc")]
            fault: None,
            timing: None,
            work: Arc::default(),
            stages: Arc::default(),
            source: source.to_owned(),
            entries: Mutex::default(),
            starts: AtomicU64::new(0),
            live: Arc::new(AtomicU64::new(0)),
            captures: AtomicU64::new(0),
            live_captures: Arc::new(AtomicU64::new(0)),
            conversions: Arc::default(),
            reuse_conversion: true,
            parallel_start: false,
            overlap_capture: false,
            prefer_bgra: false,
            damage: None,
            incremental: None,
            bgra_sources: AtomicU64::new(0),
            extended_hold: false,
            isolate_cpu: false,
            cpu_live: Arc::default(),
            cpu_starts: AtomicU64::new(0),
            overlap_count: Arc::default(),
            immediate_join: false,
            admission: None,
            monitor: None,
        }
    }
    pub(crate) fn capture_counts(&self) -> (u64, u64) {
        (
            self.captures.load(Ordering::Acquire),
            self.live_captures.load(Ordering::Acquire),
        )
    }
    fn acquire(&self, backend: &SessionBackend) -> Result<(RawFeed, RawReader), ApiError> {
        let mut source = backend.open_capture(Some(&self.source))?;
        if self.prefer_bgra
            && matches!(
                self.provider,
                Some(ozma_encode::registry::AvcProvider::Software)
            )
            && source.prefer_opaque_bgra()
        {
            self.bgra_sources.fetch_add(1, Ordering::Relaxed);
        }
        let format = source.format();
        let acquisition = Arc::new(AtomicU64::new(u64::MAX));
        source.set_capture_fence(acquisition.clone());
        let damage = self.damage.clone();
        let full_read = damage.as_ref().and_then(|_| {
            let request = Arc::new(SyncMutex::new(false));
            source
                .enable_damage_reads(request.clone())
                .then_some(request)
        });
        if let Some(updates) = &self.updates {
            source.set_update_hints(updates.clone());
        }
        let (join, extra) = if self.immediate_join {
            let (send, requests) = tokio::sync::mpsc::channel(1);
            source.set_join_requests(requests);
            let (extra, _) = broadcast::channel(1);
            (Some((send, extra.downgrade())), Some(extra))
        } else {
            (None, None)
        };
        // Raw frames are self-contained; slow encoders can skip directly to
        // the latest picture. Frame clones share immutable Bytes storage.
        let (tx, frames) = broadcast::channel(1);
        let capture = self.graph.capture(format);
        let reads: Option<Arc<SyncMutex<ReadTimes>>> =
            self.admission.as_ref().map(|_| Arc::default());
        let last_extra = Arc::new(AtomicU64::new(u64::MAX));
        let raw = RawFeed {
            full_read,
            last_extra: last_extra.clone(),
            reads: reads.clone(),
            join,
            capture: capture.weak(),
            format,
            frames: tx.downgrade(),
            acquisition,
        };
        let live = self.live_captures.clone();
        let work = self.work.clone();
        self.captures.fetch_add(1, Ordering::Release);
        let observations = self.observations.clone();
        let phases = self.phases.clone();
        if phases.is_some() {
            source.enable_read_scheduling();
        }
        live.fetch_add(1, Ordering::Release);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _=tx.closed()=>break,
                    result=source.next_frame()=>match result{
                        Ok(frame) if frame.format()==format=>{
                            work.captures.fetch_add(1, Ordering::Relaxed);
                            if let (Some(sink),Some((count,reason)))=(&damage,source.last_damage_read()) {
                                let _=sink.try_send((frame.sequence(),count,reason));
                            }
                            if let Some(sink)=&phases {
                                if let (Some(start),Some([a,b,c,d,e]))=(source.last_read_start(),source.last_read_phases()) {
                                    let _=sink.try_send((frame.sequence(),[start,a,b,c,d,e,Clock::now()],source.last_read_scheduling()));
                                }
                            }
                            if let Some(sink)=&observations {
                                if let Some(start)=source.last_read_start() {
                                    let _=sink.try_send((frame.sequence(),start,Clock::now()));
                                }
                            }
                            if let Some(times)=&reads {times.lock().unwrap().record(frame.sequence(),source.last_read_start());}
                            tracing::debug!(target: "ozma_video::phase", raw_seq = frame.sequence());
                            if source.is_join_picture(){
                                last_extra.store(frame.sequence(),Ordering::Release);
                                if let Some(extra)=&extra{let _=extra.send(frame);}
                            } else if tx.send(frame).is_err(){break;}
                        },
                        Ok(_)=>{
                            tracing::debug!(target:"ozma_video::phase", capture_end="format_changed");
                            break;
                        },
                        Err(error)=>{
                            tracing::debug!(target:"ozma_video::phase", capture_end="source_error", %error);
                            break;
                        },
                    }
                }
            }
            drop(tx);
            if !matches!(
                timeout(Duration::from_secs(2), source.stop()).await,
                Ok(Ok(()))
            ) {
                tracing::warn!("shared X11 capture stop failed or timed out");
            }
            drop(source);
            drop(capture);
            live.fetch_sub(1, Ordering::Release);
        });
        Ok((
            raw,
            RawReader {
                stages: None,
                first: None,
                id: self.source.clone(),
                format,
                frames,
                minimum: 0,
            },
        ))
    }
    pub(crate) fn live(&self) -> u64 {
        self.live.load(Ordering::Acquire)
    }
    pub(crate) async fn counts(&self) -> (u64, usize) {
        let entries = self.entries.lock().await;
        let viewers = entries
            .iter()
            .filter_map(|e| e.frames.upgrade())
            .map(|tx| tx.receiver_count())
            .sum();
        (self.starts.load(Ordering::Relaxed), viewers)
    }
    fn accepts(&self, session: &Session) -> bool {
        let spec = &session.spec;
        let [track] = spec.tracks.as_slice() else {
            return false;
        };
        !spec.principal.trim().is_empty()
            && session.permissions == PermissionSet::from_iter([Permission::View])
            && spec.privacy == Default::default()
            && spec.input == Default::default()
            && spec.audio == Default::default()
            && track.kind == TrackKind::Capture
            && track.source_id.as_deref() == Some(&self.source)
            && track.format.is_none()
            && track.mode.is_none()
            && track.display.is_none()
            && !track.hdr
    }
}

pub(super) enum VideoFeed {
    Private(RunningPipeline),
    Shared {
        delivery: Delivery,
        frames: broadcast::Receiver<EncodedFrame>,
        refresh: Refresh,
        minimum: u64,
        needs_key: AtomicBool,
    },
}

impl VideoFeed {
    pub(super) async fn recv(&mut self) -> Option<EncodedFrame> {
        match self {
            Self::Private(p) => p.recv().await,
            Self::Shared {
                delivery,
                frames,
                refresh,
                minimum,
                needs_key,
                ..
            } => loop {
                match frames.recv().await {
                    Ok(_) if !delivery.allowed() => return None,
                    Ok(frame) if frame.sequence() < *minimum => {
                        if frame.is_keyframe() {
                            refresh.request(*minimum);
                        }
                    }
                    Ok(frame) if needs_key.load(Ordering::Relaxed) && !frame.is_keyframe() => {}
                    Ok(frame) => {
                        needs_key.store(false, Ordering::Relaxed);
                        delivery.work.dequeues.fetch_add(1, Ordering::Relaxed);
                        delivery
                            .work
                            .dequeue_bytes
                            .fetch_add(frame.data().len() as u64, Ordering::Relaxed);
                        tracing::trace!(target: "ozma_video::phase", delivery = delivery.lease.node().id, viewer_seq = frame.sequence());
                        return Some(frame);
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !delivery.allowed() {
                            return None;
                        }
                        delivery.work.lagged.fetch_add(1, Ordering::Relaxed);
                        *frames = frames.resubscribe();
                        needs_key.store(true, Ordering::Relaxed);
                        refresh.request(*minimum);
                    }
                }
            },
        }
    }
    pub(super) fn request_keyframe(&self) {
        match self {
            Self::Private(p) => p.request_keyframe(),
            Self::Shared {
                delivery,
                refresh,
                minimum,
                needs_key,
                ..
            } => {
                if !delivery.allowed() {
                    return;
                }
                delivery.work.requests.fetch_add(1, Ordering::Relaxed);
                // Only this receiver lost its reference chain. Other viewers
                // can keep consuming deltas until the shared encoder emits IDR.
                needs_key.store(true, Ordering::Relaxed);
                refresh.request(*minimum);
            }
        }
    }
    pub(super) async fn stop(self) {
        if let Self::Private(p) = self {
            let _ = p.cancel_and_wait().await;
        }
    }
}

pub(super) async fn open(
    backend: &Arc<SessionBackend>,
    session: &Session,
    direct: bool,
) -> Result<(VideoFeed, bool), ApiError> {
    let Some(pool) = backend.shared_avc.as_ref().filter(|pool| {
        direct
            && pool.accepts(session)
            && !backend.manager().is_setup_session(&session.id)
            && !backend.is_offline_session(&session.id)
    }) else {
        let (p, ready) = start_media(backend, session, None, None, None).await?;
        return Ok((VideoFeed::Private(p), ready));
    };
    let mut entries = pool.entries.lock().await;
    if !backend
        .manager()
        .allows_video(&session.id, &session.spec.client_id)
    {
        return Err(ApiError::new(
            ozma_protocol::codes::FORBIDDEN,
            "Video grant expired",
        ));
    }
    entries.retain(|e| e.frames.strong_count() > 0);
    let limits = AvcLimits::resolve(backend, &session.spec);
    for entry in entries.iter() {
        // The viewer identity is checked separately on every outgoing fragment.
        if !entry.limits.accepts(&entry.spec, limits, &session.spec) {
            continue;
        }
        let Some(tx) = entry.frames.upgrade() else {
            continue;
        };
        let frames = tx.subscribe();
        if tx.receiver_count() == 1 {
            continue;
        }
        let admitted = pool.timing.as_ref().map(|_| Clock::now());
        let minimum = entry.raw.admission_fence();
        if minimum == u64::MAX {
            continue;
        }
        let Some(delivery) = entry.encoder.upgrade().and_then(|e| e.delivery()) else {
            continue;
        };
        entry.refresh.request(minimum);
        if let (Some(sink), Some(at)) = (&pool.timing, admitted) {
            let _ = sink.try_send(AvcTiming::Join {
                encoder: delivery.node().input.unwrap(),
                minimum,
                at,
            });
        }
        pool.work.resident_joins.fetch_add(1, Ordering::Relaxed);
        tracing::debug!(target: "ozma_video::phase", join_min = minimum, join_encoder = delivery.node().input.unwrap());
        return Ok((
            VideoFeed::Shared {
                delivery: Delivery::new(backend, session, delivery, pool.work.clone()),
                frames,
                minimum,
                needs_key: AtomicBool::new(true),
                refresh: entry.refresh.clone(),
            },
            true,
        ));
    }
    let reusable = entries
        .iter()
        .filter(|e| {
            same_capture(&e.spec, &session.spec)
                && e.frames.upgrade().is_some_and(|tx| tx.receiver_count() > 0)
        })
        .find_map(|e| {
            e.raw
                .subscribe(&pool.source)
                .map(|reader| (e.raw.clone(), reader, e.conversion.upgrade()))
        });
    let (raw, mut reader, previous) = match reusable {
        Some(pair) => pair,
        None => {
            let (raw, reader) = pool.acquire(backend)?;
            (raw, reader, None)
        }
    };
    let stages = pool.stages.clone();
    reader.stages = Some(stages.clone());
    let conversion = match previous.filter(|c| pool.reuse_conversion && c.cache.is_some()) {
        Some(c) => c,
        None => {
            let lease = raw
                .capture
                .upgrade()
                .and_then(|c| c.i420())
                .ok_or_else(|| ApiError::invalid("Unavailable shared RGB capture"))?;
            let cache = (lease.node().reserved_bytes > 0)
                .then(|| Arc::new(SharedI420::new(pool.conversions.clone())));
            Arc::new(HostConversion { lease, cache })
        }
    };
    let encoder = conversion
        .lease
        .avc(limits.fps, limits.kbps)
        .ok_or_else(|| ApiError::invalid("Invalid AVC limits"))?;
    let delivery = encoder.delivery().expect("AVC output");
    if reader.minimum != 0 {
        tracing::debug!(target: "ozma_video::phase", join_min = reader.minimum, join_encoder = encoder.node().id);
        if let Some((send, _)) = &raw.join {
            if let Some(gate) = &pool.admission {
                if let Ok(slot) = send.try_reserve() {
                    let samples = entries
                        .iter()
                        .filter(|e| {
                            Weak::ptr_eq(&e.raw.capture, &raw.capture)
                                && e.frames.strong_count() > 0
                        })
                        .map(|e| *e.sample.lock().unwrap())
                        .collect::<Vec<_>>();
                    let mut gate = gate.lock().unwrap();
                    let decision = if let Some(monitor) = &pool.monitor {
                        let load = monitor.snapshot();
                        if let Some(s) = load {
                            tracing::debug!(target:"ozma_video::phase",millicores=s.millicores,rss_bytes=s.rss,available_bytes=s.available,cpu_stall=s.cpu_stall,memory_stall=s.memory_stall);
                        }
                        gate.checked_request(
                            Clock::now(),
                            raw.format.width,
                            raw.format.height,
                            samples,
                            monitor.limits,
                            load,
                        )
                    } else {
                        gate.request(Clock::now(), raw.format.width, raw.format.height, samples)
                    };
                    drop(gate);
                    tracing::debug!(target:"ozma_video::phase",join_decision=?decision);
                    if decision == Decision::Allow {
                        slot.send(reader.minimum);
                    } else {
                        reader.first = None;
                    }
                } else {
                    reader.first = None;
                    tracing::debug!(target:"ozma_video::phase",join_decision="Busy");
                }
            } else {
                let _ = send.try_send(reader.minimum);
            }
        }
    }
    let encoder_id = encoder.node().id;
    let (mut pipeline, ready) = start_media(
        backend,
        session,
        Some(Box::new(reader)),
        conversion.cache.clone(),
        raw.join.as_ref().map(|_| raw.last_extra.clone()),
    )
    .await?;
    let (tx, frames) = broadcast::channel(4);
    let refresh = pipeline.refresh_handle();
    let reads = raw.reads.clone();
    let sample = Arc::new(SyncMutex::new(None));
    entries.push(Entry {
        limits,
        sample: sample.clone(),
        encoder: encoder.weak(),
        conversion: Arc::downgrade(&conversion),
        spec: session.spec.clone(),
        frames: tx.downgrade(),
        refresh: refresh.clone(),
        raw,
    });
    pool.starts.fetch_add(1, Ordering::Relaxed);
    let live = pool.live.clone();
    let work = pool.work.clone();
    let timing = pool.timing.clone();
    #[cfg(feature = "resident-nvenc")]
    let auto_events = pool.auto.as_ref().map(|(_, events)| events.clone());
    live.fetch_add(1, Ordering::Release);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=tx.closed()=>break,
                next=pipeline.recv()=>{
                    let Some(frame)=next else{break};
                    work.output(&frame);
                    #[cfg(feature="resident-nvenc")]
                    if let Some(events)=&auto_events {
                        let _=events.try_send(ProviderEvent::Published(frame.sequence()));
                    }
                    if let Some(times)=&reads {
                        let observed=times.lock().unwrap().sample(frame.sequence(),Clock::now());
                        *sample.lock().unwrap()=observed;
                    }
                    if frame.is_keyframe() {
                        if let Some(sink)=&timing {
                            let _=sink.try_send(AvcTiming::Key{encoder:encoder_id,sequence:frame.sequence(),at:Clock::now()});
                        }
                        tracing::debug!(target: "ozma_video::phase", key_seq = frame.sequence(), key_encoder = encoder_id);
                    }
                    if tx.send(frame).is_err(){break;}
                }
            }
        }
        match pipeline.cancel_and_wait().await {
            Ok(m) => {
                let mut totals = stages.finished.lock().unwrap();
                totals.pipelines += 1;
                totals.admitted += m.frames_captured;
                totals.encoded += m.frames_encoded;
                totals.input_full += m.input_full;
                totals.output_full += m.output_full;
                totals.dependent_drops += m.dependent_drops;
            }
            Err(error) => tracing::warn!(%error,"shared AVC pipeline ended with error"),
        }
        drop(conversion);
        drop(encoder);
        live.fetch_sub(1, Ordering::Release);
    });
    Ok((
        VideoFeed::Shared {
            delivery: Delivery::new(backend, session, delivery, pool.work.clone()),
            frames,
            refresh,
            minimum: 0,
            needs_key: AtomicBool::new(true),
        },
        ready,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(sequence: u64, key: bool) -> EncodedFrame {
        EncodedFrame::new(
            ozma_protocol::MediaFormat::new(ozma_protocol::Codec::H264, 64, 48, 30, 1000),
            0,
            sequence,
            key,
            vec![1],
        )
        .unwrap()
    }

    #[tokio::test]
    async fn raw_join_filters_in_flight_and_skips_backlog() {
        let full = Arc::new(SyncMutex::new(false));
        let (tx, _original) = broadcast::channel(1);
        let format = FrameFormat::rgb24(2, 2);
        let raw = RawFeed {
            last_extra: Arc::new(AtomicU64::new(u64::MAX)),
            reads: None,
            join: None,
            capture: Weak::new(),
            format,
            frames: tx.downgrade(),
            acquisition: Arc::new(AtomicU64::new(u64::MAX)),
            full_read: Some(full.clone()),
        };
        assert!(raw.subscribe("x11").is_none());
        assert!(!*full.lock().unwrap());
        raw.acquisition.store(5, Ordering::SeqCst);
        let mut reader = raw.subscribe("x11").unwrap();
        assert!(*full.lock().unwrap());
        let send = |n| {
            tx.send(Frame::with_data(format, n, n, false, vec![0; 12]).unwrap())
                .unwrap()
        };
        send(4);
        assert!(timeout(Duration::from_millis(5), reader.next_frame())
            .await
            .is_err());
        send(5);
        send(6);
        assert_eq!(reader.next_frame().await.unwrap().sequence(), 6);
        drop(tx);
        assert!(matches!(
            reader.next_frame().await,
            Err(MediaError::EndOfStream)
        ));
    }

    #[test]
    fn feedback_requires_exact_capture_sequence() {
        let now = Clock::now();
        let mut times = ReadTimes::default();
        times.record(2, Some(now));
        assert_eq!(
            times.sample(2, now + Duration::from_millis(3)).unwrap().age,
            Duration::from_millis(3)
        );
        times.record(10, Some(now));
        assert!(times.sample(2, now).is_none());
        times.record(18, None);
        assert!(times.sample(18, now).is_none());
    }

    #[tokio::test]
    async fn extra_capture_only_feeds_a_waiting_new_encoder() {
        let (tx, mut established) = broadcast::channel(1);
        let (extra, _) = broadcast::channel(1);
        let (send, _requests) = tokio::sync::mpsc::channel(1);
        let format = FrameFormat::rgb24(2, 2);
        let raw = RawFeed {
            last_extra: Arc::new(AtomicU64::new(u64::MAX)),
            reads: None,
            join: Some((send, extra.downgrade())),
            capture: Weak::new(),
            format,
            frames: tx.downgrade(),
            acquisition: Arc::new(AtomicU64::new(5)),
            full_read: None,
        };
        let picture = |n| Frame::with_data(format, n, n, false, vec![0; 12]).unwrap();
        let mut first = raw.subscribe("x11").unwrap();
        raw.acquisition.store(6, Ordering::SeqCst);
        let mut later = raw.subscribe("x11").unwrap();
        extra.send(picture(5)).unwrap();
        assert_eq!(first.next_frame().await.unwrap().sequence(), 5);
        assert!(established.try_recv().is_err());
        tx.send(picture(6)).unwrap();
        assert_eq!(later.next_frame().await.unwrap().sequence(), 6);
        assert_eq!(first.next_frame().await.unwrap().sequence(), 6);
        assert_eq!(established.recv().await.unwrap().sequence(), 6);
        assert_eq!(extra.receiver_count(), 0);
    }

    fn encoder(graph: &Arc<Graph>) -> Arc<Lease> {
        graph
            .capture(FrameFormat::rgb24(64, 48))
            .i420()
            .unwrap()
            .avc(30, 1000)
            .unwrap()
    }

    #[test]
    fn update_hints_require_the_named_pool() {
        let (_, rx) = tokio::sync::watch::channel(Clock::now());
        let mut b = Arc::into_inner(backend()).unwrap();
        assert!(b.shared_avc.is_none());
        b.shared_avc = Some(Registry::new("primary"));
        assert!(b.with_x11_updates("secondary", rx.clone()).is_err());
        let b = Arc::into_inner(backend()).unwrap();
        assert!(b.with_x11_updates("primary", rx).is_err());
    }

    fn backend() -> Arc<SessionBackend> {
        use ozma_auth::{ConsentPolicy, MachineClass};
        Arc::new(SessionBackend::new(
            ozma_protocol::NodeCapabilities::fake("shared-test"),
            ConsentPolicy::for_machine(MachineClass::Server),
        ))
    }

    fn delivery(
        b: &Arc<SessionBackend>,
        encoder: &Arc<Lease>,
        client: &str,
        work: Arc<Work>,
    ) -> Delivery {
        Delivery::new(b, &authorize(b, client), encoder.delivery().unwrap(), work)
    }

    fn authorize(b: &SessionBackend, client: &str) -> Session {
        let mut spec = spec();
        spec.client_id = ClientId::new(client);
        let manager = b.manager();
        let s = manager
            .create(
                spec,
                PermissionSet::from_iter([Permission::View]),
                now_micros() / 1_000_000,
            )
            .unwrap();
        manager.start(&s.id).unwrap();
        manager.mark_streaming(&s.id).unwrap();
        manager.join(&s.id, &s.spec.client_id).unwrap();
        s
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires disposable 640x480 OV_TEST_XVFB"]
    async fn authorized_native_fanout_accounts_once_and_drains() {
        use ozma_auth::{ConsentPolicy, MachineClass};
        use ozma_capture::{x11::X11CaptureConfig, CaptureRegistry};
        use ozma_protocol::{EncoderBackend, NodeCapabilities};
        let mut caps = NodeCapabilities::fake("shared-test");
        caps.encode[0].backend = EncoderBackend::Software;
        let mut capture = X11CaptureConfig::new(std::env::var("OV_TEST_XVFB").unwrap())
            .with_identity("x11", "fixture")
            .with_dimensions(640, 480)
            .with_fps(30);
        capture.fast_start = true;
        let b = Arc::new(
            SessionBackend::new(caps, ConsentPolicy::for_machine(MachineClass::Server))
                .with_capture_registry(CaptureRegistry::new().with_x11_display(capture))
                .with_shared_x11("x11")
                .unwrap(),
        );
        timeout(Duration::from_secs(8), async {
            let first = authorize(&b, "one");
            let (mut a, _) = open(&b, &first, true).await.unwrap();
            assert!(a.recv().await.unwrap().is_keyframe());
            let second = authorize(&b, "two");
            let third = authorize(&b, "three");
            let (p, q) = tokio::join!(open(&b, &second, true), open(&b, &third, true));
            let (mut p, _) = p.unwrap();
            let (mut q, _) = q.unwrap();
            assert_eq!(b.shared_video_counts().await, (1, 3));
            assert_eq!(b.shared_capture_counts(), (1, 1));
            assert_eq!(b.shared_video_operations().len(), 6);
            let (left, right) = tokio::join!(p.recv(), q.recv());
            assert!(left.unwrap().is_keyframe() && right.unwrap().is_keyframe());
            p.request_keyframe();
            assert!(p.recv().await.unwrap().is_keyframe());
            let measured = b.shared_video_work();
            assert_eq!(measured.viewer_frames, 4);
            assert_eq!(measured.refresh_requests, 1);
            assert!(measured.capture_frames >= measured.encoder_outputs && measured.keyframes >= 2);
            assert!(measured.viewer_bytes > 0 && measured.encoder_bytes > 0);
            b.manager().stop(&second.id, EndReason::Failed).unwrap();
            assert!(p.recv().await.is_none());
            p.stop().await;
            a.stop().await;
            assert!(q.recv().await.is_some());
            q.stop().await;
            while b.shared_capture_counts().1 != 0 || b.active_shared_video_pipelines() != 0 {
                tokio::task::yield_now().await;
            }
            assert!(b.shared_video_operations().is_empty());
            assert_eq!(b.shared_video_work().viewer_frames, 5);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn join_excludes_old_key_and_dependent_frames() {
        let b = backend();
        let (tx, frames) = broadcast::channel(4);
        let requests = Refresh::default();
        let mut sub = VideoFeed::Shared {
            delivery: delivery(&b, &encoder(&Graph::new(0)), "one", Arc::default()),
            frames,
            refresh: requests.clone(),
            minimum: 4,
            needs_key: AtomicBool::new(true),
        };
        for (seq, key) in [(3, true), (4, false), (5, true), (6, false)] {
            tx.send(frame(seq, key)).unwrap();
        }
        assert_eq!(sub.recv().await.unwrap().sequence(), 5);
        assert_eq!(sub.recv().await.unwrap().sequence(), 6);
        assert!(!requests.take_if_due(3));
        assert!(requests.take_if_due(4));
    }

    #[tokio::test]
    async fn lagging_subscriber_skips_to_refresh_without_stalling_peer() {
        let b = backend();
        let work = Arc::<Work>::default();
        let (tx, frames) = broadcast::channel(2);
        let mut healthy = tx.subscribe();
        let requests = Refresh::default();
        let mut sub = VideoFeed::Shared {
            delivery: delivery(&b, &encoder(&Graph::new(0)), "one", work.clone()),
            frames,
            refresh: requests.clone(),
            minimum: 0,
            needs_key: AtomicBool::new(false),
        };
        for i in 0..4 {
            tx.send(frame(i, false)).unwrap();
            assert_eq!(healthy.recv().await.unwrap().sequence(), i);
        }
        let send = async {
            while !requests.take_if_due(4) {
                tokio::task::yield_now().await;
            }
            tx.send(frame(4, false)).unwrap();
            tx.send(frame(5, true)).unwrap();
        };
        let (got, ()) = tokio::join!(sub.recv(), send);
        assert_eq!(got.unwrap().sequence(), 5);
        sub.stop().await;
        assert_eq!(tx.receiver_count(), 1);
        assert_eq!(work.snapshot().lag_events, 1);
    }

    #[tokio::test]
    async fn refresh_is_local_and_shared_work_follows_delivery_leases() {
        let b = backend();
        let graph = Graph::new(0);
        let avc = encoder(&graph);
        let work = Arc::<Work>::default();
        let (tx, _) = broadcast::channel(4);
        let requests = Refresh::default();
        let subscribe = |name| VideoFeed::Shared {
            delivery: delivery(&b, &avc, name, work.clone()),
            frames: tx.subscribe(),
            refresh: requests.clone(),
            minimum: 0,
            needs_key: AtomicBool::new(false),
        };
        let mut a = subscribe("one");
        let mut peer = subscribe("two");
        assert_eq!(graph.snapshot().len(), 5);
        a.request_keyframe();
        a.request_keyframe();
        assert!(requests.take_if_due(1));
        assert!(!requests.take_if_due(1));
        let publish = |f: EncodedFrame| {
            work.output(&f);
            tx.send(f).unwrap();
        };
        publish(frame(1, false));
        publish(frame(2, true));
        let (first, other) = tokio::join!(a.recv(), peer.recv());
        assert_eq!(first.unwrap().sequence(), 2);
        assert_eq!(other.unwrap().sequence(), 1);
        assert_eq!(peer.recv().await.unwrap().sequence(), 2);
        let VideoFeed::Shared { delivery, .. } = &a else {
            unreachable!()
        };
        b.manager()
            .stop(&delivery.session, EndReason::Failed)
            .unwrap();
        a.request_keyframe();
        assert!(!requests.take_if_due(3));
        publish(frame(3, false));
        assert!(a.recv().await.is_none());
        a.stop().await;
        assert_eq!(graph.snapshot().len(), 4);
        assert_eq!(peer.recv().await.unwrap().sequence(), 3);
        peer.stop().await;
        drop(avc);
        assert!(graph.snapshot().is_empty());
        assert_eq!(
            work.snapshot(),
            SharedVideoWork {
                encoder_outputs: 3,
                encoder_bytes: 3,
                keyframes: 1,
                viewer_frames: 4,
                viewer_bytes: 4,
                refresh_requests: 2,
                ..Default::default()
            }
        );
    }

    fn spec() -> SessionSpec {
        SessionSpec {
            client_id: ClientId::new("one"),
            principal: "alice".into(),
            tracks: vec![ozma_protocol::TrackSpec {
                track_id: ozma_protocol::TrackId::new("v"),
                kind: TrackKind::Capture,
                source_id: Some("x11".into()),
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
        }
    }

    #[test]
    fn resident_avc_requires_matching_resolved_limits_and_scope() {
        let b = backend();
        let original = spec();
        let limits = AvcLimits::resolve(&b, &original);
        let mut viewer = original.clone();
        viewer.client_id = ClientId::new("second");
        viewer.quality = Some(ozma_protocol::QualityPreference {
            max_fps: 30,
            max_bitrate_kbps: 2000,
        });
        let requested = AvcLimits::resolve(&b, &viewer);
        assert!(limits.accepts(&original, requested, &viewer));
        assert!(!limits.accepts(
            &original,
            AvcLimits {
                fps: limits.fps + 1,
                ..limits
            },
            &viewer
        ));
        assert!(!limits.accepts(
            &original,
            AvcLimits {
                kbps: limits.kbps + 1,
                ..limits
            },
            &viewer
        ));
        viewer.principal = "bob".into();
        assert!(!limits.accepts(&original, requested, &viewer));
        viewer.principal = original.principal.clone();
        viewer.privacy.disconnect_on_local_unlock = true;
        assert!(!limits.accepts(&original, requested, &viewer));
    }

    #[test]
    fn separate_principals_policies_and_sources() {
        let mut spec = spec();
        let base = spec.clone();
        spec.client_id = ClientId::new("two");
        assert!(compatible(&base, &spec));
        spec.principal = "bob".into();
        assert!(!same_capture(&base, &spec));
        assert!(!compatible(&base, &spec));
        spec = base.clone();
        spec.tracks[0].source_id = Some("other".into());
        assert!(!same_capture(&base, &spec));
        assert!(!compatible(&base, &spec));
        spec = base.clone();
        spec.privacy.disconnect_on_local_unlock = true;
        assert!(!same_capture(&base, &spec));
        assert!(!compatible(&base, &spec));
        spec = base.clone();
        spec.quality = Some(ozma_protocol::QualityPreference {
            max_fps: 15,
            max_bitrate_kbps: 1000,
        });
        assert!(same_capture(&base, &spec));
        assert!(!compatible(&base, &spec));
    }
}
