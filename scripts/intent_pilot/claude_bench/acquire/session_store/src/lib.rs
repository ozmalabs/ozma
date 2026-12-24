//! Durable framed transcript store with read-only `mmap` views.
//!
//! File format (all integers little-endian):
//!
//! * 64-byte file header: `OZSTORE1`, version 1, header length 64, flags 0,
//!   reserved zeros, and SHA-256 of the first 32 header bytes.
//! * Record frame: 64-byte header followed by the UTF-8 payload. The header
//!   holds `REC1`, flags 0, sequence number, absolute payload offset, payload
//!   length, reserved zeros and SHA-256 of the payload.
//! * 80-byte checkpoint (`<path>.checkpoint`): `OZCKPT01`, version 1, flags 0,
//!   generation, committed byte length, committed record count, reserved
//!   zeros, and SHA-256 of the committed transcript prefix.
//!
//! Opening validates the file header and checkpoint, scans frames, and
//! recovers a truncated or uncheckpointed tail by truncating to the last
//! complete valid record and rewriting the checkpoint atomically. Message
//! bytes are never copied into owned Rust strings: [`Store::message`] borrows
//! a UTF-8 slice directly from the read-only mapping and validates UTF-8 only
//! when that message is requested.

use std::ffi::c_void;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::ptr;

use sha2::{Digest, Sha256};

pub const HEADER_LEN: u64 = 64;
pub const RECORD_HEADER_LEN: u64 = 64;
pub const CHECKPOINT_LEN: usize = 80;

const FILE_MAGIC: &[u8; 8] = b"OZSTORE1";
const RECORD_MAGIC: &[u8; 4] = b"REC1";
const CHECKPOINT_MAGIC: &[u8; 8] = b"OZCKPT01";
const FORMAT_VERSION: u32 = 1;

const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 2;

extern "C" {
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> i32;
}

struct Mapping {
    ptr: *mut u8,
    len: usize,
}

// The mapping is read-only after construction and is only exposed through
// shared borrows. Sending ownership to another thread is sound for Linux mmap.
unsafe impl Send for Mapping {}

impl Mapping {
    fn map(file: &File) -> Result<Self> {
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| StoreError::InvalidInput("file is too large to map".into()))?;
        if len == 0 {
            return Err(StoreError::MalformedHeader(
                "cannot map an empty transcript file".into(),
            ));
        }
        // SAFETY: the file descriptor is valid and open for at least the
        // mapping's lifetime, and `len` is the current file size.
        let raw = unsafe {
            mmap(
                ptr::null_mut(),
                len,
                PROT_READ,
                MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if raw == (!0usize as *mut c_void) || raw.is_null() {
            return Err(StoreError::Io(std::io::Error::last_os_error()));
        }
        Ok(Self {
            ptr: raw.cast::<u8>(),
            len,
        })
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` is a live read-only mapping of `len` bytes. Borrowing
        // rules on `&self` keep this slice valid until the mapping is dropped.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`len` came from a successful `mmap` call above.
        unsafe {
            munmap(self.ptr.cast::<c_void>(), self.len);
        }
    }
}

/// Result of opening, appending to, or recovering a transcript.
#[derive(Debug)]
pub enum StoreError {
    Io(std::io::Error),
    MalformedHeader(String),
    MalformedCheckpoint(String),
    MalformedRecord { offset: u64, message: String },
    OutOfRange { index: usize, count: usize },
    InvalidUtf8 { index: usize },
    FileChanged { expected: u64, actual: u64 },
    InvalidInput(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::MalformedHeader(message) => write!(f, "malformed header: {message}"),
            Self::MalformedCheckpoint(message) => {
                write!(f, "malformed or invalid checkpoint: {message}")
            }
            Self::MalformedRecord { offset, message } => {
                write!(f, "malformed record at byte {offset}: {message}")
            }
            Self::OutOfRange { index, count } => {
                write!(f, "message index {index} out of range for {count} records")
            }
            Self::InvalidUtf8 { index } => {
                write!(f, "message {index} is not valid UTF-8")
            }
            Self::FileChanged { expected, actual } => write!(
                f,
                "transcript length changed since open: expected {expected} bytes, found {actual}"
            ),
            Self::InvalidInput(message) => write!(f, "invalid input: {message}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Whether the open operation used an intact checkpoint or had to recover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Integrity {
    Ok,
    Recovered,
}

impl Integrity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Recovered => "recovered",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub bytes: u64,
    pub records: u64,
    pub generation: u64,
    pub integrity: Integrity,
}

/// Metadata for one message. `offset` is the absolute byte offset of the
/// UTF-8 payload in the transcript file. No message bytes are copied here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageMeta {
    pub seq: u64,
    pub offset: u64,
    pub length: u64,
    pub sha256: [u8; 32],
}

impl MessageMeta {
    pub fn sha256_hex(&self) -> String {
        hex(&self.sha256)
    }
}

#[derive(Clone, Copy, Debug)]
struct Checkpoint {
    generation: u64,
    bytes: u64,
    records: u64,
    sha256: [u8; 32],
}

enum Frame {
    Complete(MessageMeta, u64),
    Incomplete,
    Invalid(String),
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn digest32(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn finish_hasher(hasher: &Sha256) -> [u8; 32] {
    let digest = hasher.clone().finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn header_bytes() -> [u8; HEADER_LEN as usize] {
    let mut header = [0u8; HEADER_LEN as usize];
    header[0..8].copy_from_slice(FILE_MAGIC);
    header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    header[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
    let digest = digest32(&header[..32]);
    header[32..64].copy_from_slice(&digest);
    header
}

fn validate_header(data: &[u8]) -> Result<()> {
    if data.len() < HEADER_LEN as usize {
        return Err(StoreError::MalformedHeader(format!(
            "file is {} bytes, shorter than the {HEADER_LEN}-byte header",
            data.len()
        )));
    }
    if &data[0..8] != FILE_MAGIC {
        return Err(StoreError::MalformedHeader(
            "magic does not match OZSTORE1".into(),
        ));
    }
    let version = u32::from_le_bytes(data[8..12].try_into().expect("4-byte slice"));
    if version != FORMAT_VERSION {
        return Err(StoreError::MalformedHeader(format!(
            "unsupported version {version}"
        )));
    }
    let header_len = u32::from_le_bytes(data[12..16].try_into().expect("4-byte slice"));
    if header_len as u64 != HEADER_LEN {
        return Err(StoreError::MalformedHeader(format!(
            "unexpected header length {header_len}"
        )));
    }
    let flags = u32::from_le_bytes(data[16..20].try_into().expect("4-byte slice"));
    if flags != 0 {
        return Err(StoreError::MalformedHeader(format!(
            "unsupported header flags {flags}"
        )));
    }
    if data[20..32].iter().any(|&byte| byte != 0) {
        return Err(StoreError::MalformedHeader(
            "reserved header bytes are nonzero".into(),
        ));
    }
    let expected = digest32(&data[..32]);
    if expected != data[32..64] {
        return Err(StoreError::MalformedHeader("header sha256 mismatch".into()));
    }
    Ok(())
}

fn encode_checkpoint(checkpoint: &Checkpoint) -> [u8; CHECKPOINT_LEN] {
    let mut bytes = [0u8; CHECKPOINT_LEN];
    bytes[0..8].copy_from_slice(CHECKPOINT_MAGIC);
    bytes[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    bytes[16..24].copy_from_slice(&checkpoint.generation.to_le_bytes());
    bytes[24..32].copy_from_slice(&checkpoint.bytes.to_le_bytes());
    bytes[32..40].copy_from_slice(&checkpoint.records.to_le_bytes());
    bytes[48..80].copy_from_slice(&checkpoint.sha256);
    bytes
}

fn decode_checkpoint(data: &[u8]) -> Result<Checkpoint> {
    if data.len() != CHECKPOINT_LEN {
        return Err(StoreError::MalformedCheckpoint(format!(
            "checkpoint is {} bytes, expected {CHECKPOINT_LEN}",
            data.len()
        )));
    }
    if &data[0..8] != CHECKPOINT_MAGIC {
        return Err(StoreError::MalformedCheckpoint(
            "magic does not match OZCKPT01".into(),
        ));
    }
    let version = u32::from_le_bytes(data[8..12].try_into().expect("4-byte slice"));
    if version != FORMAT_VERSION {
        return Err(StoreError::MalformedCheckpoint(format!(
            "unsupported version {version}"
        )));
    }
    let flags = u32::from_le_bytes(data[12..16].try_into().expect("4-byte slice"));
    if flags != 0 {
        return Err(StoreError::MalformedCheckpoint(format!(
            "unsupported flags {flags}"
        )));
    }
    if data[40..48].iter().any(|&byte| byte != 0) {
        return Err(StoreError::MalformedCheckpoint(
            "reserved bytes are nonzero".into(),
        ));
    }
    let generation = u64::from_le_bytes(data[16..24].try_into().expect("8-byte slice"));
    let bytes = u64::from_le_bytes(data[24..32].try_into().expect("8-byte slice"));
    let records = u64::from_le_bytes(data[32..40].try_into().expect("8-byte slice"));
    if bytes < HEADER_LEN {
        return Err(StoreError::MalformedCheckpoint(format!(
            "committed length {bytes} is shorter than the header"
        )));
    }
    let mut sha256 = [0u8; 32];
    sha256.copy_from_slice(&data[48..80]);
    Ok(Checkpoint {
        generation,
        bytes,
        records,
        sha256,
    })
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

pub fn checkpoint_path(path: &Path) -> PathBuf {
    sibling_with_suffix(path, ".checkpoint")
}

fn load_checkpoint(path: &Path) -> Result<Option<Checkpoint>> {
    match fs::read(path) {
        Ok(data) => decode_checkpoint(&data).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StoreError::Io(error)),
    }
}

fn sync_parent_directory(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let directory = match parent {
        Some(parent) => parent,
        None => Path::new("."),
    };
    let dir = File::open(directory)?;
    dir.sync_all()?;
    Ok(())
}

fn write_checkpoint(path: &Path, checkpoint: &Checkpoint) -> Result<()> {
    let bytes = encode_checkpoint(checkpoint);
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp_path = PathBuf::from(tmp_name);
    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        sync_parent_directory(path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

fn parse_frame(data: &[u8], pos: u64, expected_seq: u64) -> Frame {
    let len = data.len() as u64;
    let header_end = match pos.checked_add(RECORD_HEADER_LEN) {
        Some(end) if end <= len => end,
        _ => return Frame::Incomplete,
    };
    let start = pos as usize;
    let header = &data[start..header_end as usize];
    if &header[0..4] != RECORD_MAGIC {
        return Frame::Invalid("record magic does not match REC1".into());
    }
    let flags = u32::from_le_bytes(header[4..8].try_into().expect("4-byte slice"));
    if flags != 0 {
        return Frame::Invalid(format!("unsupported record flags {flags}"));
    }
    let seq = u64::from_le_bytes(header[8..16].try_into().expect("8-byte slice"));
    let offset = u64::from_le_bytes(header[16..24].try_into().expect("8-byte slice"));
    let payload_len = u32::from_le_bytes(header[24..28].try_into().expect("4-byte slice")) as u64;
    let reserved = u32::from_le_bytes(header[28..32].try_into().expect("4-byte slice"));
    if reserved != 0 {
        return Frame::Invalid("reserved record header bytes are nonzero".into());
    }
    if seq != expected_seq {
        return Frame::Invalid(format!("record sequence {seq}, expected {expected_seq}"));
    }
    if offset != header_end {
        return Frame::Invalid(format!(
            "record payload offset {offset}, expected {header_end}"
        ));
    }
    let end = match header_end.checked_add(payload_len) {
        Some(end) => end,
        None => return Frame::Invalid("record length overflows".into()),
    };
    if end > len {
        return Frame::Incomplete;
    }
    let payload = &data[header_end as usize..end as usize];
    let digest = digest32(payload);
    if digest != header[32..64] {
        return Frame::Invalid("record payload sha256 mismatch".into());
    }
    Frame::Complete(
        MessageMeta {
            seq,
            offset,
            length: payload_len,
            sha256: digest,
        },
        end,
    )
}

fn scan_authoritative(
    data: &[u8],
    mut pos: u64,
    end: u64,
    mut expected_seq: u64,
) -> Result<(Vec<MessageMeta>, u64, bool)> {
    let mut records = Vec::new();
    let mut truncated = false;
    while pos < end {
        match parse_frame(data, pos, expected_seq) {
            Frame::Complete(meta, next) => {
                if next > end {
                    return Err(StoreError::MalformedRecord {
                        offset: pos,
                        message: "record extends past the scanned range".into(),
                    });
                }
                records.push(meta);
                pos = next;
                expected_seq += 1;
            }
            Frame::Incomplete => {
                truncated = true;
                break;
            }
            Frame::Invalid(message) => {
                return Err(StoreError::MalformedRecord {
                    offset: pos,
                    message,
                });
            }
        }
    }
    Ok((records, pos, truncated))
}

fn scan_strict_prefix(
    data: &[u8],
    end: u64,
    mut expected_seq: u64,
) -> Result<(Vec<MessageMeta>, u64)> {
    if end > data.len() as u64 {
        return Err(StoreError::MalformedCheckpoint(
            "checkpoint length exceeds file size".into(),
        ));
    }
    let mut records = Vec::new();
    let mut pos = HEADER_LEN;
    while pos < end {
        match parse_frame(data, pos, expected_seq) {
            Frame::Complete(meta, next) => {
                if next > end {
                    return Err(StoreError::MalformedRecord {
                        offset: pos,
                        message: "record crosses the checkpointed prefix boundary".into(),
                    });
                }
                records.push(meta);
                pos = next;
                expected_seq += 1;
            }
            Frame::Incomplete => {
                return Err(StoreError::MalformedRecord {
                    offset: pos,
                    message: "incomplete record inside the checkpointed prefix".into(),
                });
            }
            Frame::Invalid(message) => {
                return Err(StoreError::MalformedRecord {
                    offset: pos,
                    message,
                });
            }
        }
    }
    Ok((records, pos))
}

fn scan_uncommitted_tail(
    data: &[u8],
    start: u64,
    end: u64,
    records: &mut Vec<MessageMeta>,
    mut expected_seq: u64,
) -> u64 {
    let mut pos = start;
    while pos < end {
        match parse_frame(data, pos, expected_seq) {
            Frame::Complete(meta, next) if next <= end => {
                records.push(meta);
                pos = next;
                expected_seq += 1;
            }
            _ => break,
        }
    }
    pos
}

/// A durable transcript handle with a read-only mapping of the file.
pub struct Store {
    path: PathBuf,
    checkpoint_path: PathBuf,
    file: File,
    mapping: Mapping,
    records: Vec<MessageMeta>,
    bytes: u64,
    generation: u64,
    integrity: Integrity,
    hasher: Sha256,
}

impl Store {
    /// Open or create a transcript at `path`, validate its header and
    /// checkpoint, and recover any truncated or uncheckpointed tail.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let existed = path.exists();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let mut file_len = file.metadata()?.len();
        if !existed || file_len == 0 {
            if existed {
                return Err(StoreError::MalformedHeader(
                    "empty transcript file has no header".into(),
                ));
            }
            let header = header_bytes();
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&header)?;
            file.sync_all()?;
            file_len = HEADER_LEN;
        }

        let checkpoint_path = checkpoint_path(&path);
        let mapping = Mapping::map(&file)?;
        validate_header(mapping.as_slice())?;
        let existing_checkpoint = load_checkpoint(&checkpoint_path)?;

        let mut records;
        let valid_end;
        let generation;
        let mut integrity = Integrity::Ok;
        let mut rewrite_checkpoint = false;
        let mut hasher;

        match existing_checkpoint {
            None => {
                let (found, end, was_truncated) =
                    scan_authoritative(mapping.as_slice(), HEADER_LEN, file_len, 0)?;
                records = found;
                valid_end = end;
                generation = 1;
                if was_truncated {
                    integrity = Integrity::Recovered;
                }
                rewrite_checkpoint = true;
                let mut fresh = Sha256::new();
                fresh.update(&mapping.as_slice()[..valid_end as usize]);
                hasher = fresh;
            }
            Some(checkpoint) => {
                if checkpoint.bytes > file_len {
                    let (found, end, _) =
                        scan_authoritative(mapping.as_slice(), HEADER_LEN, file_len, 0)?;
                    records = found;
                    valid_end = end;
                    generation = checkpoint.generation.checked_add(1).ok_or_else(|| {
                        StoreError::MalformedCheckpoint("generation overflow".into())
                    })?;
                    integrity = Integrity::Recovered;
                    rewrite_checkpoint = true;
                    let mut fresh = Sha256::new();
                    fresh.update(&mapping.as_slice()[..valid_end as usize]);
                    hasher = fresh;
                } else {
                    let prefix = &mapping.as_slice()[..checkpoint.bytes as usize];
                    let actual = digest32(prefix);
                    if actual != checkpoint.sha256 {
                        return Err(StoreError::MalformedCheckpoint(
                            "sha256 does not match the committed transcript prefix".into(),
                        ));
                    }
                    let (found, end) = scan_strict_prefix(mapping.as_slice(), checkpoint.bytes, 0)?;
                    if end != checkpoint.bytes || found.len() as u64 != checkpoint.records {
                        return Err(StoreError::MalformedCheckpoint(format!(
                            "record count or boundary mismatch: found {} records ending at {end}, checkpoint has {} records ending at {}",
                            found.len(),
                            checkpoint.records,
                            checkpoint.bytes
                        )));
                    }
                    records = found;
                    let mut running = Sha256::new();
                    running.update(prefix);
                    hasher = running;
                    if checkpoint.bytes < file_len {
                        let seq = records.len() as u64;
                        let last_good = scan_uncommitted_tail(
                            mapping.as_slice(),
                            checkpoint.bytes,
                            file_len,
                            &mut records,
                            seq,
                        );
                        if last_good > checkpoint.bytes {
                            hasher.update(
                                &mapping.as_slice()[checkpoint.bytes as usize..last_good as usize],
                            );
                        }
                        valid_end = last_good;
                        generation = checkpoint.generation.checked_add(1).ok_or_else(|| {
                            StoreError::MalformedCheckpoint("generation overflow".into())
                        })?;
                        integrity = Integrity::Recovered;
                        rewrite_checkpoint = true;
                    } else {
                        valid_end = checkpoint.bytes;
                        generation = checkpoint.generation;
                    }
                }
            }
        }

        drop(mapping);
        if valid_end < file_len {
            file.set_len(valid_end)?;
            file.sync_all()?;
            file_len = valid_end;
        }
        debug_assert_eq!(file_len, valid_end);
        let mapping = Mapping::map(&file)?;
        if rewrite_checkpoint {
            let next = Checkpoint {
                generation,
                bytes: valid_end,
                records: records.len() as u64,
                sha256: finish_hasher(&hasher),
            };
            write_checkpoint(&checkpoint_path, &next)?;
        }

        Ok(Self {
            path,
            checkpoint_path,
            file,
            mapping,
            records,
            bytes: valid_end,
            generation,
            integrity,
            hasher,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn count(&self) -> usize {
        self.records.len()
    }

    /// Append one UTF-8 message, durably frame it, fsync the payload, and
    /// rewrite the checkpoint with the next generation and prefix SHA-256.
    pub fn append(&mut self, text: &str) -> Result<u64> {
        let actual = self.file.metadata()?.len();
        if actual != self.bytes {
            return Err(StoreError::FileChanged {
                expected: self.bytes,
                actual,
            });
        }
        let payload = text.as_bytes();
        let payload_len = u32::try_from(payload.len()).map_err(|_| {
            StoreError::InvalidInput("message exceeds the 4 GiB frame length limit".into())
        })?;
        let seq = self.records.len() as u64;
        let payload_offset = self
            .bytes
            .checked_add(RECORD_HEADER_LEN)
            .ok_or_else(|| StoreError::InvalidInput("file offset overflow".into()))?;
        let frame_len = RECORD_HEADER_LEN
            .checked_add(u64::from(payload_len))
            .ok_or_else(|| StoreError::InvalidInput("frame length overflow".into()))?;
        let new_bytes = self
            .bytes
            .checked_add(frame_len)
            .ok_or_else(|| StoreError::InvalidInput("file length overflow".into()))?;
        let digest = digest32(payload);

        let mut header = [0u8; RECORD_HEADER_LEN as usize];
        header[0..4].copy_from_slice(RECORD_MAGIC);
        header[8..16].copy_from_slice(&seq.to_le_bytes());
        header[16..24].copy_from_slice(&payload_offset.to_le_bytes());
        header[24..28].copy_from_slice(&payload_len.to_le_bytes());
        header[32..64].copy_from_slice(&digest);

        self.file.seek(SeekFrom::Start(self.bytes))?;
        self.file.write_all(&header)?;
        self.file.write_all(payload)?;
        self.file.sync_data()?;

        let mut next_hasher = self.hasher.clone();
        next_hasher.update(header);
        next_hasher.update(payload);
        let next_generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| StoreError::InvalidInput("generation overflow".into()))?;
        let checkpoint = Checkpoint {
            generation: next_generation,
            bytes: new_bytes,
            records: seq + 1,
            sha256: finish_hasher(&next_hasher),
        };
        if let Err(error) = write_checkpoint(&self.checkpoint_path, &checkpoint) {
            let _ = self.file.set_len(self.bytes);
            let _ = self.file.sync_all();
            return Err(error);
        }
        let next_mapping = Mapping::map(&self.file)?;

        self.mapping = next_mapping;
        self.records.push(MessageMeta {
            seq,
            offset: payload_offset,
            length: u64::from(payload_len),
            sha256: digest,
        });
        self.bytes = new_bytes;
        self.generation = next_generation;
        self.hasher = next_hasher;
        Ok(seq)
    }

    /// Borrow the mapped bytes of one message without validating UTF-8.
    pub fn message_bytes(&self, index: usize) -> Result<&[u8]> {
        let meta = self.meta(index)?;
        let start = meta.offset as usize;
        let end = start
            .checked_add(meta.length as usize)
            .ok_or(StoreError::OutOfRange {
                index,
                count: self.records.len(),
            })?;
        Ok(&self.mapping.as_slice()[start..end])
    }

    /// Borrow one message as a UTF-8 slice directly from the read-only map.
    /// UTF-8 is validated lazily, only for the requested message.
    pub fn message(&self, index: usize) -> Result<&str> {
        let bytes = self.message_bytes(index)?;
        std::str::from_utf8(bytes).map_err(|_| StoreError::InvalidUtf8 { index })
    }

    pub fn meta(&self, index: usize) -> Result<MessageMeta> {
        self.records
            .get(index)
            .cloned()
            .ok_or(StoreError::OutOfRange {
                index,
                count: self.records.len(),
            })
    }

    pub fn meta_json(&self, index: usize) -> Result<String> {
        let meta = self.meta(index)?;
        Ok(format!(
            "{{\"seq\":{},\"offset\":{},\"length\":{},\"sha256\":\"{}\"}}",
            meta.seq,
            meta.offset,
            meta.length,
            meta.sha256_hex()
        ))
    }

    pub fn stats(&self) -> Stats {
        Stats {
            bytes: self.bytes,
            records: self.records.len() as u64,
            generation: self.generation,
            integrity: self.integrity,
        }
    }

    pub fn stats_json(&self) -> String {
        let stats = self.stats();
        format!(
            "{{\"bytes\":{},\"records\":{},\"generation\":{},\"integrity\":\"{}\"}}",
            stats.bytes,
            stats.records,
            stats.generation,
            stats.integrity.as_str()
        )
    }

    /// Hex SHA-256 of the committed transcript prefix (the checkpoint digest).
    pub fn committed_sha256_hex(&self) -> String {
        hex(&finish_hasher(&self.hasher))
    }

    /// Borrow the complete read-only mapping. Used to verify slice borrowing
    /// in tests and diagnostics; normal access should use `message`.
    pub fn mapped_bytes(&self) -> &[u8] {
        self.mapping.as_slice()
    }

    /// Release the handle and unmap the file.
    pub fn close(self) {}
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .field("stats", &self.stats())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "session-store-test-{tag}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn file(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_record_frame(file: &mut File, seq: u64, payload: &[u8]) -> u64 {
        let offset = file.metadata().expect("metadata").len();
        let mut header = [0u8; 64];
        header[0..4].copy_from_slice(RECORD_MAGIC);
        header[8..16].copy_from_slice(&seq.to_le_bytes());
        header[16..24].copy_from_slice(&(offset + 64).to_le_bytes());
        header[24..28].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        header[32..64].copy_from_slice(&digest32(payload));
        file.seek(SeekFrom::Start(offset)).expect("seek");
        file.write_all(&header).expect("write header");
        file.write_all(payload).expect("write payload");
        offset + 64 + payload.len() as u64
    }

    #[test]
    fn append_read_meta_stats_and_borrowed_slice() {
        let dir = TempDir::new("basic");
        let path = dir.file("transcript.bin");
        let mut store = Store::open(&path).expect("open");
        let initial = store.stats();
        assert_eq!(initial.bytes, HEADER_LEN);
        assert_eq!(initial.records, 0);
        assert_eq!(initial.generation, 1);
        assert_eq!(initial.integrity, Integrity::Ok);
        assert_eq!(fs::metadata(&path).expect("stat").len(), HEADER_LEN);

        assert_eq!(store.append("alpha β").expect("append"), 0);
        assert_eq!(store.append("second\nline").expect("append"), 1);
        assert_eq!(store.count(), 2);
        assert_eq!(store.message(0).expect("read"), "alpha β");
        assert_eq!(store.message(1).expect("read"), "second\nline");

        let first = store.message(0).expect("read").as_ptr();
        let again = store.message(0).expect("read").as_ptr();
        assert_eq!(first, again, "message slices must be borrowed, not copied");
        let mapped = store.mapped_bytes();
        let start = mapped.as_ptr() as usize;
        let end = start + mapped.len();
        assert!((start..end).contains(&(first as usize)));
        assert_eq!(&store.message_bytes(1).expect("bytes"), b"second\nline");

        let meta0 = store.meta(0).expect("meta");
        assert_eq!(meta0.seq, 0);
        assert_eq!(meta0.offset, HEADER_LEN + RECORD_HEADER_LEN);
        assert_eq!(meta0.length, "alpha β".len() as u64);
        assert_eq!(meta0.sha256_hex(), hex(&digest32("alpha β".as_bytes())));
        let meta_json: serde_json::Value =
            serde_json::from_str(&store.meta_json(1).expect("meta json")).expect("json");
        assert_eq!(meta_json["seq"], 1);
        assert_eq!(
            meta_json["offset"],
            meta0.offset + 64 + "alpha β".len() as u64
        );
        assert_eq!(meta_json["length"], "second\nline".len());

        let stats = store.stats();
        assert_eq!(stats.bytes, fs::metadata(&path).expect("stat").len());
        assert_eq!(stats.records, 2);
        assert_eq!(stats.generation, 3);
        assert_eq!(stats.integrity, Integrity::Ok);
        let stats_json: serde_json::Value =
            serde_json::from_str(&store.stats_json()).expect("stats json");
        assert_eq!(stats_json["bytes"], stats.bytes);
        assert_eq!(stats_json["records"], 2);
        assert_eq!(stats_json["generation"], 3);
        assert_eq!(stats_json["integrity"], "ok");

        store.close();
        let reopened = Store::open(&path).expect("reopen");
        assert_eq!(reopened.stats(), stats);
        assert_eq!(reopened.message(0).expect("read"), "alpha β");
        assert_eq!(reopened.message(1).expect("read"), "second\nline");
    }

    #[test]
    fn rejects_malformed_headers() {
        let dir = TempDir::new("headers");

        let empty = dir.file("empty.bin");
        fs::write(&empty, []).expect("write");
        assert!(matches!(
            Store::open(&empty),
            Err(StoreError::MalformedHeader(_))
        ));

        let short = dir.file("short.bin");
        fs::write(&short, b"OZSTORE1").expect("write");
        assert!(matches!(
            Store::open(&short),
            Err(StoreError::MalformedHeader(_))
        ));

        let bad_magic = dir.file("magic.bin");
        let mut header = header_bytes();
        header[0] = b'X';
        fs::write(&bad_magic, header).expect("write");
        assert!(matches!(
            Store::open(&bad_magic),
            Err(StoreError::MalformedHeader(_))
        ));

        let bad_version = dir.file("version.bin");
        let mut header = header_bytes();
        header[8..12].copy_from_slice(&2u32.to_le_bytes());
        let digest = digest32(&header[..32]);
        header[32..64].copy_from_slice(&digest);
        fs::write(&bad_version, header).expect("write");
        assert!(matches!(
            Store::open(&bad_version),
            Err(StoreError::MalformedHeader(_))
        ));

        let bad_checksum = dir.file("checksum.bin");
        let mut header = header_bytes();
        header[40] ^= 0xff;
        fs::write(&bad_checksum, header).expect("write");
        assert!(matches!(
            Store::open(&bad_checksum),
            Err(StoreError::MalformedHeader(_))
        ));
    }

    #[test]
    fn rejects_out_of_range_indices() {
        let dir = TempDir::new("range");
        let path = dir.file("transcript.bin");
        let mut store = Store::open(&path).expect("open");
        assert!(matches!(
            store.message(0),
            Err(StoreError::OutOfRange { index: 0, count: 0 })
        ));
        assert!(matches!(
            store.meta(0),
            Err(StoreError::OutOfRange { index: 0, count: 0 })
        ));
        store.append("one").expect("append");
        assert!(matches!(
            store.message(1),
            Err(StoreError::OutOfRange { index: 1, count: 1 })
        ));
        assert!(matches!(
            store.meta_json(1),
            Err(StoreError::OutOfRange { .. })
        ));
    }

    #[test]
    fn validates_utf8_lazily_only_when_message_is_requested() {
        let dir = TempDir::new("utf8");
        let path = dir.file("invalid-utf8.bin");
        let mut file = File::create(&path).expect("create");
        file.write_all(&header_bytes()).expect("header");
        let invalid = [b'o', b'k', 0xff, 0xfe];
        write_record_frame(&mut file, 0, &invalid);
        file.sync_all().expect("sync");
        drop(file);

        let store = Store::open(&path).expect("open validates framing and checksums");
        assert_eq!(store.count(), 1);
        let meta = store.meta(0).expect("meta");
        assert_eq!(meta.length, invalid.len() as u64);
        assert_eq!(meta.sha256_hex(), hex(&digest32(&invalid)));
        assert_eq!(store.message_bytes(0).expect("bytes"), invalid);
        assert!(matches!(
            store.message(0),
            Err(StoreError::InvalidUtf8 { index: 0 })
        ));
    }

    #[test]
    fn recovers_truncated_tail_and_updates_checkpoint() {
        let dir = TempDir::new("truncate");
        let path = dir.file("transcript.bin");
        let mut store = Store::open(&path).expect("open");
        store.append("first").expect("append");
        store.append("second message").expect("append");
        store
            .append("third message that will be cut")
            .expect("append");
        let before = store.stats();
        assert_eq!(before.generation, 4);
        let good_meta = store.meta(1).expect("meta");
        let good_end = good_meta.offset + good_meta.length;
        let second_frame_end = store.meta(2).expect("meta").offset - RECORD_HEADER_LEN;
        drop(store);

        let full_len = fs::metadata(&path).expect("stat").len();
        assert_eq!(second_frame_end, good_end);
        assert!(full_len > second_frame_end);
        // Cut through the payload of the third record.
        let file = OpenOptions::new().write(true).open(&path).expect("open");
        file.set_len(full_len - 7).expect("truncate");
        file.sync_all().expect("sync");
        drop(file);

        let mut recovered = Store::open(&path).expect("recover");
        let stats = recovered.stats();
        assert_eq!(stats.records, 2);
        assert_eq!(stats.bytes, second_frame_end);
        assert_eq!(stats.generation, before.generation + 1);
        assert_eq!(stats.integrity, Integrity::Recovered);
        assert_eq!(fs::metadata(&path).expect("stat").len(), second_frame_end);
        assert_eq!(recovered.message(0).expect("read"), "first");
        assert_eq!(recovered.message(1).expect("read"), "second message");
        assert!(matches!(
            recovered.message(2),
            Err(StoreError::OutOfRange { index: 2, count: 2 })
        ));

        // A second open uses the repaired checkpoint without further recovery.
        let again = Store::open(&path).expect("reopen");
        assert_eq!(again.stats().records, 2);
        assert_eq!(again.stats().generation, stats.generation);
        assert_eq!(again.stats().integrity, Integrity::Ok);

        // Truncation in the middle of a record header also recovers.
        recovered.append("fourth").expect("append");
        let len_with_fourth = fs::metadata(&path).expect("stat").len();
        let fourth_offset = recovered.meta(2).expect("meta").offset - RECORD_HEADER_LEN;
        drop(recovered);
        let file = OpenOptions::new().write(true).open(&path).expect("open");
        file.set_len(fourth_offset + 17).expect("truncate header");
        file.sync_all().expect("sync");
        drop(file);
        let header_cut = Store::open(&path).expect("recover header cut");
        assert_eq!(header_cut.stats().records, 2);
        assert_eq!(header_cut.stats().integrity, Integrity::Recovered);
        assert!(len_with_fourth > fourth_offset);
    }

    #[test]
    fn rejects_checkpoint_sha256_mismatch() {
        let dir = TempDir::new("cp-sha");
        let path = dir.file("transcript.bin");
        let mut store = Store::open(&path).expect("open");
        store.append("alpha").expect("append");
        store.append("beta").expect("append");
        drop(store);

        let mut bytes = fs::read(&path).expect("read");
        let flip_at = HEADER_LEN as usize + RECORD_HEADER_LEN as usize;
        bytes[flip_at] ^= 0x01;
        fs::write(&path, bytes).expect("write");
        let error = Store::open(&path).expect_err("must reject");
        assert!(matches!(error, StoreError::MalformedCheckpoint(_)));
        assert!(error.to_string().contains("sha256"));
    }

    #[test]
    fn write_after_checkpoint_recovers_complete_tail_and_discards_garbage() {
        let dir = TempDir::new("tail");
        let path = dir.file("transcript.bin");
        let checkpoint = checkpoint_path(&path);

        let mut store = Store::open(&path).expect("open");
        store.append("committed").expect("append");
        let committed_stats = store.stats();
        drop(store);
        let old_checkpoint = fs::read(&checkpoint).expect("read checkpoint");

        let mut store = Store::open(&path).expect("reopen");
        store
            .append("written after old checkpoint")
            .expect("append");
        let second_meta = store.meta(1).expect("meta");
        drop(store);
        // Restore the old checkpoint so the second frame is uncheckpointed.
        fs::write(&checkpoint, &old_checkpoint).expect("restore checkpoint");

        let recovered = Store::open(&path).expect("recover tail");
        let stats = recovered.stats();
        assert_eq!(stats.records, 2);
        assert_eq!(stats.integrity, Integrity::Recovered);
        assert_eq!(stats.generation, committed_stats.generation + 1);
        assert_eq!(
            recovered.message(1).expect("read"),
            "written after old checkpoint"
        );
        assert_eq!(stats.bytes, second_meta.offset + second_meta.length);
        drop(recovered);

        // Uncheckpointed garbage after the committed prefix is truncated away.
        let path = dir.file("garbage.bin");
        let mut store = Store::open(&path).expect("open");
        store.append("kept").expect("append");
        let keep_stats = store.stats();
        drop(store);
        let cp_path = checkpoint_path(&path);
        let mut file = OpenOptions::new().append(true).open(&path).expect("open");
        file.write_all(b"not a valid frame").expect("write garbage");
        file.sync_all().expect("sync");
        drop(file);
        let recovered = Store::open(&path).expect("recover garbage");
        assert_eq!(recovered.stats().records, 1);
        assert_eq!(recovered.stats().bytes, keep_stats.bytes);
        assert_eq!(recovered.stats().integrity, Integrity::Recovered);
        assert_eq!(fs::metadata(&path).expect("stat").len(), keep_stats.bytes);
        drop(recovered);
        let clean = Store::open(&path).expect("reopen clean");
        assert_eq!(clean.stats().integrity, Integrity::Ok);
        assert_eq!(clean.message(0).expect("read"), "kept");
        assert!(cp_path.exists());
    }

    #[test]
    fn two_handles_map_read_only_concurrently() {
        let dir = TempDir::new("two");
        let path = dir.file("transcript.bin");
        let mut writer = Store::open(&path).expect("open");
        writer.append("shared one").expect("append");
        writer.append("shared two").expect("append");
        drop(writer);

        let first = Store::open(&path).expect("open first");
        let mut second = Store::open(&path).expect("open second");
        let first_ptr = first.message(1).expect("read first").as_ptr();
        let second_ptr = second.message(1).expect("read second").as_ptr();
        assert_eq!(first.message(0).expect("read"), "shared one");
        assert_eq!(second.message(0).expect("read"), "shared one");
        assert_eq!(first.message(1).expect("read"), "shared two");
        assert_eq!(second.message(1).expect("read"), "shared two");
        assert!((first.mapped_bytes().as_ptr_range()).contains(&first_ptr));
        assert!((second.mapped_bytes().as_ptr_range()).contains(&second_ptr));
        assert_eq!(first.stats().bytes, second.stats().bytes);

        // Appending through one handle refreshes its mapping; the other
        // handle retains its independent snapshot until reopened.
        let mut first = first;
        first.append("third").expect("append third");
        assert_eq!(first.count(), 3);
        assert_eq!(first.message(2).expect("read"), "third");
        assert_eq!(second.count(), 2);
        assert!(matches!(
            second.append("stale writer"),
            Err(StoreError::FileChanged { .. })
        ));
        drop(second);
        let refreshed = Store::open(&path).expect("reopen");
        assert_eq!(refreshed.count(), 3);
        assert_eq!(refreshed.message(2).expect("read"), "third");
    }
}
