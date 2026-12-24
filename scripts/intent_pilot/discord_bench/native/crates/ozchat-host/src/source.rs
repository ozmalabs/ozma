//! Mmap-backed transcript/index source for the native host (OS-specific file APIs live here,
//! never in ozchat-core). Transcripts stay mmap'd zero-copy for the active channel; index
//! files are mmap'd, validated by core and decoded into compact active arrays.
use memmap2::MmapOptions;
use ozchat_core::engine_lazy::TranscriptSource;
use ozchat_core::error::{
    CoreError, CoreResult, CORRUPT_INDEX, CORRUPT_RECORD, CORRUPT_TRANSCRIPT, IO,
};
use std::fs::File;
use std::path::{Path, PathBuf};

pub struct MmapSource {
    data_dir: PathBuf,
    active: Option<(String, memmap2::Mmap)>,
    pub mmap_transcript_loads: u64,
    pub mmap_index_loads: u64,
    pub mapped_bytes: u64,
}

impl MmapSource {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            active: None,
            mmap_transcript_loads: 0,
            mmap_index_loads: 0,
            mapped_bytes: 0,
        }
    }

    fn transcript_path(&self, channel: &str) -> PathBuf {
        self.data_dir.join("t").join(format!("{channel}.log"))
    }
    fn index_path(&self, channel: &str) -> PathBuf {
        self.data_dir.join("i").join(format!("{channel}.idx"))
    }
}

impl TranscriptSource for MmapSource {
    fn close(&mut self) {
        self.active = None;
    }

    fn open(&mut self, channel: &str) -> CoreResult<usize> {
        let path = self.transcript_path(channel);
        let file = File::open(&path).map_err(|e| {
            CoreError::new(
                CORRUPT_TRANSCRIPT,
                format!("cannot open transcript for {channel}: {e}"),
            )
        })?;
        let meta = file
            .metadata()
            .map_err(|e| CoreError::new(IO, format!("fstat transcript failed: {e}")))?;
        let len = meta.len() as usize;
        if len == 0 {
            return Err(CoreError::new(
                CORRUPT_TRANSCRIPT,
                format!("empty transcript for {channel}"),
            ));
        }
        // Safety: read-only private mapping of a host-owned immutable snapshot file.
        let mmap = unsafe { MmapOptions::new().map(&file) }.map_err(|e| {
            CoreError::new(
                CORRUPT_TRANSCRIPT,
                format!("cannot mmap transcript for {channel}: {e}"),
            )
        })?;
        self.mmap_transcript_loads += 1;
        self.mapped_bytes = len as u64;
        self.active = Some((channel.to_string(), mmap));
        Ok(len)
    }

    fn read_active(&mut self, offset: usize, len: usize) -> CoreResult<&[u8]> {
        let (_, map) = self
            .active
            .as_ref()
            .ok_or_else(|| CoreError::new(CORRUPT_RECORD, "no active transcript mapping"))?;
        map.get(offset..offset + len)
            .ok_or_else(|| CoreError::new(CORRUPT_RECORD, "short read from mapped transcript"))
    }

    fn load_index(&mut self, channel: &str) -> CoreResult<Vec<u8>> {
        let path = self.index_path(channel);
        let file = File::open(&path).map_err(|e| {
            CoreError::new(
                CORRUPT_INDEX,
                format!("cannot read index for {channel}: {e}"),
            )
        })?;
        let meta = file.metadata().map_err(|e| {
            CoreError::new(
                CORRUPT_INDEX,
                format!("cannot stat index for {channel}: {e}"),
            )
        })?;
        let len = meta.len() as usize;
        if len == 0 {
            return Ok(Vec::new());
        }
        // mmap the index file, then copy into an owned buffer (validated/decoded by core).
        let mm = unsafe { MmapOptions::new().map(&file) }.map_err(|e| {
            CoreError::new(
                CORRUPT_INDEX,
                format!("cannot mmap index for {channel}: {e}"),
            )
        })?;
        self.mmap_index_loads += 1;
        Ok(mm.to_vec())
    }
}
