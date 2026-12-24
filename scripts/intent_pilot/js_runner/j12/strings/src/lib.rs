//! Bounded, kernel-sealed read-only backing for immutable UTF-16 JS strings.
//!
//! Every backing copies its input into a private anonymous `memfd` created with
//! `MFD_ALLOW_SEALING`, applies
//! `F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL`, verifies the
//! seals, and only then maps the memfd `PROT_READ | MAP_SHARED`.  The input
//! fixture file is read once and closed; it is never mapped or modified.  No
//! writable mapping, mutable slice, or JS buffer view is ever exposed.  A
//! `Backing` is kept alive by `Arc` references held by open handles and native
//! external-string finalizers; the memfd inode stays alive through the mapping
//! until `Backing::drop` unmaps it after the last user.
//!
//! Process-wide sealed live bytes and live backing handles are reserved
//! atomically before copying, so concurrent isolates cannot exceed the caps.
//! The copy into the memfd charges every backing byte (including shmem pages
//! not read through a bounded viewport).

#![forbid(unsafe_op_in_unsafe_fn)]

use std::error::Error;
use std::ffi::{c_char, c_int, c_void};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;

/// Hard per-backing upper bound (256 MiB). The process-wide live cap is lower.
pub const MAX_BACKING_BYTES: usize = 256 * 1024 * 1024;
/// Hard upper bound on one external-string range (32 Mi UTF-16 code units).
pub const MAX_RANGE_UNITS: usize = 32 * 1024 * 1024;
/// Strict process-wide cap on live sealed backing bytes (96 MiB).
pub const MAX_LIVE_SEALED_BYTES: usize = 96 * 1024 * 1024;
/// Strict process-wide cap on live sealed backings / handles.
pub const MAX_LIVE_BACKINGS: usize = 64;
/// Required kernel seals: WRITE | SHRINK | GROW | SEAL.
pub const REQUIRED_SEALS: u32 = 0b1111;

const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 1;
const O_CLOEXEC: i32 = 0o2000000;
const O_NOFOLLOW: i32 = 0o400000;
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;
const MFD_CLOEXEC: u32 = 0x0001;
const MFD_ALLOW_SEALING: u32 = 0x0002;
const F_ADD_SEALS: c_int = 1033;
const F_GET_SEALS: c_int = 1034;
const F_SEAL_SEAL: c_int = 0x0001;
const F_SEAL_SHRINK: c_int = 0x0002;
const F_SEAL_GROW: c_int = 0x0004;
const F_SEAL_WRITE: c_int = 0x0008;
const SEALS_TO_ADD: c_int = F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL;
const COPY_CHUNK_BYTES: usize = 64 * 1024;

type MmapResult = *mut c_void;

extern "C" {
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> MmapResult;
    fn munmap(addr: *mut c_void, length: usize) -> i32;
    fn geteuid() -> u32;
    fn memfd_create(name: *const c_char, flags: u32) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
}

/// Error returned by backing validation, sealed allocation, or range checks.
#[derive(Debug)]
pub enum BackingError {
    Io(&'static str, io::Error),
    Reject(&'static str),
    Range(&'static str),
    Capacity(&'static str),
}

impl fmt::Display for BackingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(what, source) => write!(f, "{what}: {source}"),
            Self::Reject(message) => f.write_str(message),
            Self::Range(message) => f.write_str(message),
            Self::Capacity(message) => f.write_str(message),
        }
    }
}

impl Error for BackingError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(_, source) => Some(source),
            Self::Reject(_) | Self::Range(_) | Self::Capacity(_) => None,
        }
    }
}

#[derive(Default)]
struct BackingCounters {
    strings: AtomicU64,
    external: AtomicU64,
    copied: AtomicU64,
    copied_units: AtomicU64,
    finalized: AtomicU64,
    live: AtomicI64,
}

struct GlobalCounters {
    live_backings: AtomicI64,
    mapped_bytes: AtomicI64,
    total_backings: AtomicU64,
    unmapped_backings: AtomicU64,
    sealed_copy_bytes: AtomicU64,
    strings: AtomicU64,
    external: AtomicU64,
    copied: AtomicU64,
    copied_units: AtomicU64,
    finalized: AtomicU64,
    live_external: AtomicI64,
    from_string_calls: AtomicU64,
    from_string_external: AtomicU64,
    from_string_fallbacks_capacity: AtomicU64,
    from_string_fallbacks_error: AtomicU64,
    from_string_empty: AtomicU64,
    from_string_copied_bytes: AtomicU64,
}

static GLOBAL: GlobalCounters = GlobalCounters {
    live_backings: AtomicI64::new(0),
    mapped_bytes: AtomicI64::new(0),
    total_backings: AtomicU64::new(0),
    unmapped_backings: AtomicU64::new(0),
    sealed_copy_bytes: AtomicU64::new(0),
    strings: AtomicU64::new(0),
    external: AtomicU64::new(0),
    copied: AtomicU64::new(0),
    copied_units: AtomicU64::new(0),
    finalized: AtomicU64::new(0),
    live_external: AtomicI64::new(0),
    from_string_calls: AtomicU64::new(0),
    from_string_external: AtomicU64::new(0),
    from_string_fallbacks_capacity: AtomicU64::new(0),
    from_string_fallbacks_error: AtomicU64::new(0),
    from_string_empty: AtomicU64::new(0),
    from_string_copied_bytes: AtomicU64::new(0),
};

/// Read-only sealed-memfd backing shared by any number of UTF-16 ranges.
///
/// The mapping is immutable for its entire lifetime. `Send` and `Sync` are
/// sound because all exposed bytes are read-only, the memfd is kernel-sealed,
/// the pointer never changes, and `Drop` runs only after the last `Arc` owner
/// (including every external-string finalizer) has released its reference.
pub struct Backing {
    ptr: *const u16,
    bytes: usize,
    units: usize,
    seals: u32,
    sealed_copy_bytes: u64,
    counters: BackingCounters,
}

// SAFETY: see the type-level invariant above. The mapping is PROT_READ,
// shared, never mutated after publication, and unmapped only in Drop.
unsafe impl Send for Backing {}
unsafe impl Sync for Backing {}

/// Snapshot of one sealed backing's string counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackingSnapshot {
    pub bytes: usize,
    pub units: usize,
    pub sealed: bool,
    pub seals: u32,
    pub sealed_copy_bytes: u64,
    pub strings: u64,
    pub external: u64,
    pub copied: u64,
    pub copied_units: u64,
    pub finalized: u64,
    pub live: i64,
}

/// Snapshot of process-wide sealed backing counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalSnapshot {
    pub live_backings: i64,
    pub mapped_bytes: i64,
    pub total_backings: u64,
    pub unmapped_backings: u64,
    pub sealed_copy_bytes: u64,
    pub strings: u64,
    pub external: u64,
    pub copied: u64,
    pub copied_units: u64,
    pub finalized: u64,
    pub live_external: i64,
    pub from_string_calls: u64,
    pub from_string_external: u64,
    pub from_string_fallbacks_capacity: u64,
    pub from_string_fallbacks_error: u64,
    pub from_string_empty: u64,
    pub from_string_copied_bytes: u64,
}

struct CapacityReservation {
    bytes: usize,
    active: bool,
}

impl CapacityReservation {
    fn reserve(bytes: usize) -> Result<Self, BackingError> {
        if !has_capacity(bytes) {
            return Err(BackingError::Capacity(
                "process-wide sealed backing byte or handle limit reached",
            ));
        }
        // First reserve one live backing/handle slot.
        loop {
            let current = GLOBAL.live_backings.load(Ordering::SeqCst);
            if current < 0 {
                return Err(BackingError::Capacity("invalid live backing counter"));
            }
            if current as usize >= MAX_LIVE_BACKINGS {
                return Err(BackingError::Capacity(
                    "process-wide sealed backing handle limit reached",
                ));
            }
            if GLOBAL
                .live_backings
                .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break;
            }
        }
        // Then reserve the sealed bytes.
        loop {
            let current = GLOBAL.mapped_bytes.load(Ordering::SeqCst);
            let Some(next) = (current >= 0)
                .then(|| (current as usize).checked_add(bytes))
                .flatten()
            else {
                GLOBAL.live_backings.fetch_sub(1, Ordering::SeqCst);
                return Err(BackingError::Capacity("mapped byte overflow"));
            };
            if next > MAX_LIVE_SEALED_BYTES {
                GLOBAL.live_backings.fetch_sub(1, Ordering::SeqCst);
                return Err(BackingError::Capacity(
                    "process-wide sealed backing byte limit reached",
                ));
            }
            if GLOBAL
                .mapped_bytes
                .compare_exchange(current, next as i64, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Ok(Self {
                    bytes,
                    active: true,
                });
            }
        }
    }

    fn commit(mut self) {
        self.active = false;
    }
}

impl Drop for CapacityReservation {
    fn drop(&mut self) {
        if self.active {
            GLOBAL
                .mapped_bytes
                .fetch_sub(self.bytes as i64, Ordering::SeqCst);
            GLOBAL.live_backings.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Conservative non-reserving capacity precheck for fail-safe fallback paths.
pub fn has_capacity(bytes: usize) -> bool {
    let live_backings = GLOBAL.live_backings.load(Ordering::SeqCst);
    let mapped_bytes = GLOBAL.mapped_bytes.load(Ordering::SeqCst);
    if live_backings < 0 || mapped_bytes < 0 {
        return false;
    }
    if live_backings as usize >= MAX_LIVE_BACKINGS {
        return false;
    }
    match (mapped_bytes as usize).checked_add(bytes) {
        Some(next) => next <= MAX_LIVE_SEALED_BYTES,
        None => false,
    }
}

fn copy_input_bytes(input: &mut File, output: &mut File, bytes: usize) -> Result<(), BackingError> {
    let mut buffer = vec![0u8; COPY_CHUNK_BYTES];
    let mut remaining = bytes;
    while remaining > 0 {
        let want = remaining.min(buffer.len());
        let read = input
            .read(&mut buffer[..want])
            .map_err(|error| BackingError::Io("read private backing", error))?;
        if read == 0 {
            return Err(BackingError::Io(
                "copy private backing",
                io::Error::new(io::ErrorKind::UnexpectedEof, "input ended early"),
            ));
        }
        output
            .write_all(&buffer[..read])
            .map_err(|error| BackingError::Io("write sealed memfd", error))?;
        remaining -= read;
    }
    Ok(())
}

fn write_utf16_units(output: &mut File, units: &[u16]) -> Result<(), BackingError> {
    let mut buffer = [0u8; 8192];
    for chunk in units.chunks(4096) {
        let mut length = 0usize;
        for unit in chunk {
            let bytes = unit.to_le_bytes();
            buffer[length] = bytes[0];
            buffer[length + 1] = bytes[1];
            length += 2;
        }
        output
            .write_all(&buffer[..length])
            .map_err(|error| BackingError::Io("write sealed memfd", error))?;
    }
    Ok(())
}

fn create_sealed_backing<F>(bytes: usize, write_body: F) -> Result<Arc<Backing>, BackingError>
where
    F: FnOnce(&mut File) -> Result<(), BackingError>,
{
    if bytes == 0 || !bytes.is_multiple_of(2) {
        return Err(BackingError::Reject(
            "backing size must be nonzero and even",
        ));
    }
    if bytes > MAX_BACKING_BYTES {
        return Err(BackingError::Reject(
            "backing exceeds the 256 MiB per-backing limit",
        ));
    }
    let reservation = CapacityReservation::reserve(bytes)?;

    // SAFETY: name is a NUL-terminated static string; flags only request
    // close-on-exec and sealing support on a private anonymous memfd.
    let fd = unsafe {
        memfd_create(
            c"ozma-j12-strings".as_ptr(),
            MFD_CLOEXEC | MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(BackingError::Io("memfd_create", io::Error::last_os_error()));
    }
    // SAFETY: memfd_create returned a fresh owned descriptor.
    let mut memfd = unsafe { File::from_raw_fd(fd) };
    write_body(&mut memfd)?;
    let actual_len = memfd
        .metadata()
        .map_err(|error| BackingError::Io("stat sealed memfd", error))?
        .len();
    if actual_len != bytes as u64 {
        return Err(BackingError::Reject(
            "sealed memfd size does not match requested backing",
        ));
    }

    // SAFETY: fd is valid; F_ADD_SEALS takes an int argument after two ints.
    let added = unsafe { fcntl(memfd.as_raw_fd(), F_ADD_SEALS, SEALS_TO_ADD) };
    if added < 0 {
        return Err(BackingError::Io("seal memfd", io::Error::last_os_error()));
    }
    // SAFETY: fd is valid and the command takes no extra argument.
    let observed = unsafe { fcntl(memfd.as_raw_fd(), F_GET_SEALS) };
    if observed < 0 {
        return Err(BackingError::Io(
            "read memfd seals",
            io::Error::last_os_error(),
        ));
    }
    if observed & SEALS_TO_ADD != SEALS_TO_ADD {
        return Err(BackingError::Reject(
            "memfd did not retain all required seals",
        ));
    }

    // SAFETY: the memfd is sealed and the file offset is irrelevant. PROT_READ
    // and MAP_SHARED create a read-only mapping; no writable alias exists.
    let mapping = unsafe {
        mmap(
            ptr::null_mut(),
            bytes,
            PROT_READ,
            MAP_SHARED,
            memfd.as_raw_fd(),
            0,
        )
    };
    if mapping == MAP_FAILED {
        return Err(BackingError::Io(
            "mmap sealed memfd",
            io::Error::last_os_error(),
        ));
    }
    // Closing the descriptor is safe: the mapping keeps the sealed memfd inode
    // alive, and no writable fd or mapping is retained.
    drop(memfd);
    reservation.commit();
    let backing = Arc::new(Backing {
        ptr: mapping.cast::<u16>(),
        bytes,
        units: bytes / 2,
        seals: observed as u32,
        sealed_copy_bytes: bytes as u64,
        counters: BackingCounters::default(),
    });
    GLOBAL.total_backings.fetch_add(1, Ordering::SeqCst);
    GLOBAL
        .sealed_copy_bytes
        .fetch_add(bytes as u64, Ordering::SeqCst);
    Ok(backing)
}

impl Backing {
    /// Validate a private synthetic input fixture, copy it into a sealed memfd,
    /// and map the sealed copy read-only. The input file is not modified and is
    /// never mapped; mutation or truncation after `open` cannot affect strings.
    ///
    /// Accepted input files are regular, one-link, owned by the effective user,
    /// mode exactly `0400`, nonzero, even-sized, and no larger than
    /// [`MAX_BACKING_BYTES`]. Symlinks are refused by `O_NOFOLLOW`.
    pub fn open(path: &Path) -> Result<Arc<Self>, BackingError> {
        let mut input: File = OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW | O_CLOEXEC)
            .open(path)
            .map_err(|error| BackingError::Io("open private backing", error))?;
        let meta = input
            .metadata()
            .map_err(|error| BackingError::Io("stat private backing", error))?;
        if !meta.file_type().is_file() {
            return Err(BackingError::Reject("backing must be a regular file"));
        }
        // SAFETY: geteuid has no preconditions and does not touch memory.
        let euid = unsafe { geteuid() };
        if meta.uid() != euid {
            return Err(BackingError::Reject(
                "backing must be owned by the effective user",
            ));
        }
        let mode = meta.mode() & 0o7777;
        if mode != 0o400 {
            return Err(BackingError::Reject("backing mode must be exactly 0400"));
        }
        if meta.nlink() != 1 {
            return Err(BackingError::Reject("backing must have exactly one link"));
        }
        let raw_len = meta.len();
        let bytes = usize::try_from(raw_len)
            .map_err(|_| BackingError::Reject("backing size does not fit in usize"))?;
        if bytes == 0 || !bytes.is_multiple_of(2) {
            return Err(BackingError::Reject(
                "backing size must be nonzero and even",
            ));
        }
        if bytes > MAX_BACKING_BYTES {
            return Err(BackingError::Reject(
                "backing exceeds the 256 MiB per-backing limit",
            ));
        }
        let backing =
            create_sealed_backing(bytes, |memfd| copy_input_bytes(&mut input, memfd, bytes))?;
        drop(input);
        Ok(backing)
    }

    /// Copy raw UTF-16 code units into a fresh sealed memfd backing.
    ///
    /// Lone surrogates are preserved as raw code units (no UTF-8 conversion).
    pub fn from_utf16(units: &[u16]) -> Result<Arc<Self>, BackingError> {
        if units.is_empty() {
            return Err(BackingError::Reject("empty UTF-16 string needs no backing"));
        }
        if units.len() > MAX_RANGE_UNITS {
            return Err(BackingError::Range(
                "string exceeds the 32 Mi code-unit limit",
            ));
        }
        let bytes = units
            .len()
            .checked_mul(2)
            .ok_or(BackingError::Range("UTF-16 byte length overflows"))?;
        create_sealed_backing(bytes, |memfd| write_utf16_units(memfd, units))
    }

    /// Number of UTF-16 code units in the sealed backing.
    pub fn units(&self) -> usize {
        self.units
    }

    /// Number of bytes in the read-only sealed mapping.
    pub fn mapped_bytes(&self) -> usize {
        self.bytes
    }

    /// Required kernel seal bits observed on the memfd.
    pub fn seals(&self) -> u32 {
        self.seals
    }

    /// Return a read-only pointer to a validated UTF-16 range.
    ///
    /// The caller must keep this `Backing` alive while using the pointer. The
    /// pointer is 2-byte aligned, points into a sealed read-only mapping, and is
    /// valid for `length_units` UTF-16 code units.
    ///
    /// # Safety
    /// The caller must not write through the returned pointer or retain it
    /// beyond the lifetime of this `Backing`.
    pub unsafe fn range_ptr(
        &self,
        offset_units: usize,
        length_units: usize,
    ) -> Result<*const u16, BackingError> {
        if length_units == 0 {
            return Err(BackingError::Range(
                "range length must be at least one UTF-16 code unit",
            ));
        }
        if length_units > MAX_RANGE_UNITS {
            return Err(BackingError::Range(
                "range exceeds the 32 Mi code-unit limit",
            ));
        }
        let end = offset_units
            .checked_add(length_units)
            .ok_or(BackingError::Range("range offset overflows"))?;
        if end > self.units {
            return Err(BackingError::Range("range is outside the mapped backing"));
        }
        // SAFETY: end <= units == bytes / 2, and the pointer came from a
        // mapping of `bytes` bytes with 2-byte aligned base.
        Ok(unsafe { self.ptr.add(offset_units) })
    }

    /// Record a successful external-string attempt.
    pub fn note_attempt(&self, length_units: usize, copied: bool) {
        let unit_count = length_units as u64;
        self.counters.strings.fetch_add(1, Ordering::SeqCst);
        GLOBAL.strings.fetch_add(1, Ordering::SeqCst);
        if copied {
            self.counters.copied.fetch_add(1, Ordering::SeqCst);
            self.counters
                .copied_units
                .fetch_add(unit_count, Ordering::SeqCst);
            GLOBAL.copied.fetch_add(1, Ordering::SeqCst);
            GLOBAL.copied_units.fetch_add(unit_count, Ordering::SeqCst);
        } else {
            self.counters.external.fetch_add(1, Ordering::SeqCst);
            self.counters.live.fetch_add(1, Ordering::SeqCst);
            GLOBAL.external.fetch_add(1, Ordering::SeqCst);
            GLOBAL.live_external.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Record that V8 disposed one external-string resource.
    pub fn note_finalized(&self) {
        self.counters.finalized.fetch_add(1, Ordering::SeqCst);
        self.counters.live.fetch_sub(1, Ordering::SeqCst);
        GLOBAL.finalized.fetch_add(1, Ordering::SeqCst);
        GLOBAL.live_external.fetch_sub(1, Ordering::SeqCst);
    }

    /// Snapshot this sealed backing's counters.
    pub fn snapshot(&self) -> BackingSnapshot {
        BackingSnapshot {
            bytes: self.bytes,
            units: self.units,
            sealed: self.seals == REQUIRED_SEALS,
            seals: self.seals,
            sealed_copy_bytes: self.sealed_copy_bytes,
            strings: self.counters.strings.load(Ordering::SeqCst),
            external: self.counters.external.load(Ordering::SeqCst),
            copied: self.counters.copied.load(Ordering::SeqCst),
            copied_units: self.counters.copied_units.load(Ordering::SeqCst),
            finalized: self.counters.finalized.load(Ordering::SeqCst),
            live: self.counters.live.load(Ordering::SeqCst),
        }
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        // SAFETY: the pointer and byte length are the exact values returned by
        // a successful mmap, and all Arc owners have released their references.
        unsafe {
            let _ = munmap(self.ptr.cast_mut().cast::<c_void>(), self.bytes);
        }
        GLOBAL.live_backings.fetch_sub(1, Ordering::SeqCst);
        GLOBAL
            .mapped_bytes
            .fetch_sub(self.bytes as i64, Ordering::SeqCst);
        GLOBAL.unmapped_backings.fetch_add(1, Ordering::SeqCst);
    }
}

/// Record one call to the JS `fromString` conversion API.
pub fn record_from_string_call() {
    GLOBAL.from_string_calls.fetch_add(1, Ordering::SeqCst);
}

/// Record successful conversion of a primitive string to an external string.
pub fn record_from_string_external(bytes: usize) {
    GLOBAL.from_string_external.fetch_add(1, Ordering::SeqCst);
    GLOBAL
        .from_string_copied_bytes
        .fetch_add(bytes as u64, Ordering::SeqCst);
}

/// Record fail-safe fallback to the original JS string on capacity exhaustion.
pub fn record_from_string_fallback_capacity() {
    GLOBAL
        .from_string_fallbacks_capacity
        .fetch_add(1, Ordering::SeqCst);
}

/// Record fail-safe fallback to the original JS string on a runtime error.
pub fn record_from_string_fallback_error() {
    GLOBAL
        .from_string_fallbacks_error
        .fetch_add(1, Ordering::SeqCst);
}

/// Record an empty primitive string returned unchanged without a backing.
pub fn record_from_string_empty() {
    GLOBAL.from_string_empty.fetch_add(1, Ordering::SeqCst);
}

/// Snapshot process-wide sealed backing counters.
pub fn global_snapshot() -> GlobalSnapshot {
    GlobalSnapshot {
        live_backings: GLOBAL.live_backings.load(Ordering::SeqCst),
        mapped_bytes: GLOBAL.mapped_bytes.load(Ordering::SeqCst),
        total_backings: GLOBAL.total_backings.load(Ordering::SeqCst),
        unmapped_backings: GLOBAL.unmapped_backings.load(Ordering::SeqCst),
        sealed_copy_bytes: GLOBAL.sealed_copy_bytes.load(Ordering::SeqCst),
        strings: GLOBAL.strings.load(Ordering::SeqCst),
        external: GLOBAL.external.load(Ordering::SeqCst),
        copied: GLOBAL.copied.load(Ordering::SeqCst),
        copied_units: GLOBAL.copied_units.load(Ordering::SeqCst),
        finalized: GLOBAL.finalized.load(Ordering::SeqCst),
        live_external: GLOBAL.live_external.load(Ordering::SeqCst),
        from_string_calls: GLOBAL.from_string_calls.load(Ordering::SeqCst),
        from_string_external: GLOBAL.from_string_external.load(Ordering::SeqCst),
        from_string_fallbacks_capacity: GLOBAL
            .from_string_fallbacks_capacity
            .load(Ordering::SeqCst),
        from_string_fallbacks_error: GLOBAL.from_string_fallbacks_error.load(Ordering::SeqCst),
        from_string_empty: GLOBAL.from_string_empty.load(Ordering::SeqCst),
        from_string_copied_bytes: GLOBAL.from_string_copied_bytes.load(Ordering::SeqCst),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn private_dir() -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ozma-j12-strings-test-{}-{nonce}-{seq}",
            std::process::id()
        ));
        fs::create_dir(&dir).expect("create private test dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod dir");
        dir
    }

    fn write_backing(dir: &Path, name: &str, units: &[u16], mode: u32) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut bytes = Vec::with_capacity(units.len() * 2);
        for unit in units {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&path, bytes).expect("write backing");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod backing");
        path
    }

    #[test]
    fn copies_private_fixture_into_sealed_memfd_and_reads_code_units() {
        let _guard = TEST_LOCK.lock().expect("test lock");
        let dir = private_dir();
        let units: Vec<u16> = vec![0x0041, 0x00e9, 0x4e2d, 0xd800, 0xdc00, 0x0000];
        let path = write_backing(&dir, "ok.bin", &units, 0o400);
        let before = fs::read(&path).expect("read fixture before open");
        let backing = Backing::open(&path).expect("open valid backing");
        assert_eq!(backing.units(), units.len());
        assert_eq!(backing.mapped_bytes(), units.len() * 2);
        assert_eq!(backing.seals(), REQUIRED_SEALS);
        assert!(backing.snapshot().sealed);
        assert_eq!(
            backing.snapshot().sealed_copy_bytes,
            (units.len() * 2) as u64
        );
        assert_eq!(fs::read(&path).expect("read fixture after open"), before);
        for (offset, expected) in units.iter().enumerate() {
            // SAFETY: range is validated and backing is alive.
            let pointer = unsafe { backing.range_ptr(offset, 1) }.expect("valid range");
            // SAFETY: pointer points to one readable u16 in the mapping.
            assert_eq!(unsafe { *pointer }, *expected);
        }
        // SAFETY: validated range inside mapping.
        let slice = unsafe {
            std::slice::from_raw_parts(backing.range_ptr(0, units.len()).unwrap(), units.len())
        };
        assert_eq!(slice, units.as_slice());
        drop(backing);
        fs::remove_dir_all(&dir).expect("cleanup dir");
    }

    #[test]
    fn source_mutation_after_open_does_not_change_sealed_backing() {
        let _guard = TEST_LOCK.lock().expect("test lock");
        let dir = private_dir();
        let units: Vec<u16> = (0..4096u32)
            .map(|value| 0x4e00 + (value % 200) as u16)
            .collect();
        let path = write_backing(&dir, "mutate.bin", &units, 0o400);
        let backing = Backing::open(&path).expect("open valid backing");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod fixture");
        fs::write(&path, b"different").expect("overwrite fixture");
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open fixture for truncate")
            .set_len(0)
            .expect("truncate fixture");
        let pointer = unsafe { backing.range_ptr(0, units.len()) }.expect("range");
        let slice = unsafe { std::slice::from_raw_parts(pointer, units.len()) };
        assert_eq!(slice, units.as_slice());
        drop(backing);
        fs::remove_dir_all(&dir).expect("cleanup dir");
    }

    #[test]
    fn rejects_invalid_files_and_ranges() {
        let _guard = TEST_LOCK.lock().expect("test lock");
        let dir = private_dir();
        let units = [0x0041u16, 0x0042, 0x0043];
        let writable = write_backing(&dir, "writable.bin", &units, 0o600);
        assert!(matches!(
            Backing::open(&writable),
            Err(BackingError::Reject(_))
        ));

        let readable = write_backing(&dir, "readable.bin", &units, 0o440);
        assert!(matches!(
            Backing::open(&readable),
            Err(BackingError::Reject(_))
        ));

        let ok = write_backing(&dir, "ok.bin", &units, 0o400);
        let link = dir.join("link.bin");
        symlink(&ok, &link).expect("symlink");
        assert!(matches!(Backing::open(&link), Err(BackingError::Io(_, _))));

        let hard = dir.join("hard.bin");
        fs::hard_link(&ok, &hard).expect("hardlink");
        assert!(matches!(Backing::open(&ok), Err(BackingError::Reject(_))));
        fs::remove_file(&hard).expect("remove hardlink");

        let odd = dir.join("odd.bin");
        fs::write(&odd, [0u8; 3]).expect("write odd");
        fs::set_permissions(&odd, fs::Permissions::from_mode(0o400)).expect("chmod odd");
        assert!(matches!(Backing::open(&odd), Err(BackingError::Reject(_))));

        let empty = dir.join("empty.bin");
        fs::write(&empty, []).expect("write empty");
        fs::set_permissions(&empty, fs::Permissions::from_mode(0o400)).expect("chmod empty");
        assert!(matches!(
            Backing::open(&empty),
            Err(BackingError::Reject(_))
        ));

        assert!(matches!(Backing::open(&dir), Err(BackingError::Reject(_))));

        let backing = Backing::open(&ok).expect("open ok");
        // SAFETY: range validation only, no dereference.
        assert!(unsafe { backing.range_ptr(0, 0) }.is_err());
        assert!(unsafe { backing.range_ptr(0, 4) }.is_err());
        assert!(unsafe { backing.range_ptr(3, 1) }.is_err());
        assert!(unsafe { backing.range_ptr(usize::MAX, 1) }.is_err());
        assert!(unsafe { backing.range_ptr(0, MAX_RANGE_UNITS + 1) }.is_err());
        drop(backing);
        fs::remove_dir_all(&dir).expect("cleanup dir");
    }

    #[test]
    fn mapping_survives_unlink_and_last_arc_drop_unmaps() {
        let _guard = TEST_LOCK.lock().expect("test lock");
        let dir = private_dir();
        let units: Vec<u16> = (0..4096u32).map(|value| value as u16).collect();
        let path = write_backing(&dir, "lifetime.bin", &units, 0o400);
        let before = global_snapshot();
        let backing = Backing::open(&path).expect("open");
        let clone = Arc::clone(&backing);
        fs::remove_file(&path).expect("unlink input fixture");
        drop(backing);
        let after_unlink = global_snapshot();
        assert_eq!(after_unlink.live_backings, before.live_backings + 1);
        assert_eq!(after_unlink.mapped_bytes, before.mapped_bytes + 8192);
        // SAFETY: clone keeps the mapping alive.
        let pointer = unsafe { clone.range_ptr(0, units.len()) }.expect("range");
        let slice = unsafe { std::slice::from_raw_parts(pointer, units.len()) };
        assert_eq!(slice, units.as_slice());
        drop(clone);
        let after_drop = global_snapshot();
        assert_eq!(after_drop.live_backings, before.live_backings);
        assert_eq!(after_drop.mapped_bytes, before.mapped_bytes);
        assert_eq!(after_drop.unmapped_backings, before.unmapped_backings + 1);
        fs::remove_dir_all(&dir).expect("cleanup dir");
    }

    #[test]
    fn from_utf16_preserves_lone_surrogates_and_unmaps() {
        let _guard = TEST_LOCK.lock().expect("test lock");
        let units = [0x0041u16, 0xd800, 0x0042, 0xdc00, 0x0000];
        let before = global_snapshot();
        let backing = Backing::from_utf16(&units).expect("from_utf16");
        assert_eq!(backing.units(), units.len());
        assert_eq!(backing.seals(), REQUIRED_SEALS);
        assert_eq!(
            global_snapshot().sealed_copy_bytes,
            before.sealed_copy_bytes + (units.len() * 2) as u64
        );
        let pointer = unsafe { backing.range_ptr(0, units.len()) }.expect("range");
        let slice = unsafe { std::slice::from_raw_parts(pointer, units.len()) };
        assert_eq!(slice, units.as_slice());
        drop(backing);
        let after = global_snapshot();
        assert_eq!(after.live_backings, before.live_backings);
        assert_eq!(after.mapped_bytes, before.mapped_bytes);
    }

    #[test]
    fn shared_backing_is_readable_from_multiple_threads() {
        let _guard = TEST_LOCK.lock().expect("test lock");
        let dir = private_dir();
        let units: Vec<u16> = (0..16384u32).map(|value| (value % 65536) as u16).collect();
        let path = write_backing(&dir, "threads.bin", &units, 0o400);
        let backing = Backing::open(&path).expect("open");
        let mut handles = Vec::new();
        for thread_index in 0..4usize {
            let clone = Arc::clone(&backing);
            let expected = units.clone();
            handles.push(std::thread::spawn(move || {
                for round in 0..64 {
                    let offset = (thread_index * 1024 + round * 7) % 1024;
                    let ptr = unsafe { clone.range_ptr(offset, 1024) }.expect("range");
                    let slice = unsafe { std::slice::from_raw_parts(ptr, 1024) };
                    assert_eq!(slice, &expected[offset..offset + 1024]);
                }
            }));
        }
        for handle in handles {
            handle.join().expect("thread join");
        }
        drop(backing);
        fs::remove_dir_all(&dir).expect("cleanup dir");
    }
}
