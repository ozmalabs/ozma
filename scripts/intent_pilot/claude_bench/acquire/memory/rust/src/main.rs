use std::env;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

const MAGIC: &[u8; 8] = b"OZMODPK1";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 52;
const PAGE_BYTES: usize = 4096;
const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 1;
const MAP_PRIVATE: i32 = 2;

extern "C" {
    fn mmap(addr: *mut u8, length: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn munmap(addr: *mut u8, length: usize) -> i32;
}

#[derive(Debug)]
struct Mapping {
    ptr: *mut u8,
    len: usize,
}

impl Mapping {
    fn new(path: &Path, private: bool) -> Result<Self, String> {
        let file = File::open(path).map_err(|err| format!("open {}: {err}", path.display()))?;
        let len = file
            .metadata()
            .map_err(|err| format!("stat {}: {err}", path.display()))?
            .len();
        let len =
            usize::try_from(len).map_err(|_| format!("pack too large: {}", path.display()))?;
        if len == 0 {
            return Err(format!("empty pack: {}", path.display()));
        }
        let flags = if private { MAP_PRIVATE } else { MAP_SHARED };
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                PROT_READ,
                flags,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr.is_null() || ptr == usize::MAX as *mut u8 {
            return Err(format!(
                "mmap {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self { ptr, len })
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = munmap(self.ptr, self.len);
        }
    }
}

#[derive(Clone, Debug)]
struct PackInfo {
    bytes: usize,
    files: usize,
    file_bytes: u64,
    payload_sha256: String,
    immutable: bool,
    write_blocked: bool,
}

struct HeldPack {
    path: PathBuf,
    mapping: Mapping,
    info: PackInfo,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let j = i * 4;
            *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn validate_entry_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.starts_with('/') || path.contains('\0') {
        return Err(format!("invalid entry path: {path:?}"));
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!("unsafe entry path: {path:?}"));
    }
    Ok(())
}

fn read_u32(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    let end = pos
        .checked_add(4)
        .filter(|end| *end <= data.len())
        .ok_or_else(|| "truncated pack entry".to_string())?;
    let value = u32::from_le_bytes([data[*pos], data[*pos + 1], data[*pos + 2], data[*pos + 3]]);
    *pos = end;
    Ok(value)
}

fn read_u64(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    let end = pos
        .checked_add(8)
        .filter(|end| *end <= data.len())
        .ok_or_else(|| "truncated pack entry".to_string())?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&data[*pos..end]);
    *pos = end;
    Ok(u64::from_le_bytes(raw))
}

fn take_bytes<'a>(data: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = pos
        .checked_add(len)
        .filter(|end| *end <= data.len())
        .ok_or_else(|| "truncated pack payload".to_string())?;
    let slice = &data[*pos..end];
    *pos = end;
    Ok(slice)
}

fn verify_mapping(
    mapping: &Mapping,
    path: &Path,
    expected: Option<&str>,
) -> Result<PackInfo, String> {
    let bytes = mapping.bytes();
    if bytes.len() < HEADER_LEN || &bytes[0..8] != MAGIC {
        return Err(format!(
            "bad pack magic or truncated header: {}",
            path.display()
        ));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != VERSION {
        return Err(format!("unsupported pack version {version}"));
    }
    let mut length_raw = [0u8; 8];
    length_raw.copy_from_slice(&bytes[12..20]);
    let payload_len = u64::from_le_bytes(length_raw);
    let payload_len_usize = usize::try_from(payload_len)
        .map_err(|_| "payload length does not fit in memory".to_string())?;
    let expected_total = HEADER_LEN
        .checked_add(payload_len_usize)
        .ok_or_else(|| "pack length overflow".to_string())?;
    if expected_total != bytes.len() {
        return Err(format!(
            "pack length mismatch: header {expected_total}, file {}",
            bytes.len()
        ));
    }
    let header_digest = &bytes[20..52];
    let payload = &bytes[HEADER_LEN..];
    let payload_digest = sha256(payload);
    if payload_digest.as_slice() != header_digest {
        return Err(format!(
            "payload checksum mismatch: header {} got {}",
            to_hex(header_digest),
            to_hex(&payload_digest)
        ));
    }
    let digest_hex = to_hex(&payload_digest);
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("invalid pack filename: {}", path.display()))?;
    let stem = filename
        .strip_suffix(".pack")
        .ok_or_else(|| format!("pack filename must end in .pack: {filename}"))?;
    if stem.len() != 64 || !stem.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("pack filename is not a sha256 address: {filename}"));
    }
    if !stem.eq_ignore_ascii_case(&digest_hex) {
        return Err(format!(
            "filename digest mismatch: filename {stem}, content {digest_hex}"
        ));
    }
    if let Some(expected_hex) = expected {
        let expected_hex = expected_hex.trim().to_ascii_lowercase();
        if expected_hex != digest_hex {
            return Err(format!(
                "expected checksum mismatch: expected {expected_hex}, got {digest_hex}"
            ));
        }
    }

    let mut pos = 0usize;
    let file_count = read_u32(payload, &mut pos)? as usize;
    if file_count > 1_000_000 {
        return Err(format!("unreasonable entry count: {file_count}"));
    }
    let mut file_bytes = 0u64;
    let mut files = 0usize;
    for _ in 0..file_count {
        let path_len = read_u32(payload, &mut pos)? as usize;
        if path_len == 0 || path_len > 4096 {
            return Err(format!("invalid entry path length: {path_len}"));
        }
        let path_bytes = take_bytes(payload, &mut pos, path_len)?;
        let entry_path =
            std::str::from_utf8(path_bytes).map_err(|_| "entry path is not UTF-8".to_string())?;
        validate_entry_path(entry_path)?;
        let data_len = read_u64(payload, &mut pos)?;
        let data_len_usize =
            usize::try_from(data_len).map_err(|_| "entry too large".to_string())?;
        let entry_digest = take_bytes(payload, &mut pos, 32)?;
        let data = take_bytes(payload, &mut pos, data_len_usize)?;
        let actual = sha256(data);
        if actual.as_slice() != entry_digest {
            return Err(format!(
                "entry checksum mismatch for {entry_path}: expected {}, got {}",
                to_hex(entry_digest),
                to_hex(&actual)
            ));
        }
        file_bytes = file_bytes
            .checked_add(data_len)
            .ok_or_else(|| "entry byte count overflow".to_string())?;
        files += 1;
    }
    if pos != payload.len() {
        return Err(format!(
            "trailing payload bytes: {} unconsumed",
            payload.len() - pos
        ));
    }

    let mut touch: u8 = 0;
    for chunk in bytes.chunks(PAGE_BYTES) {
        touch ^= chunk[0];
        if chunk.len() > 1 {
            touch ^= chunk[chunk.len() - 1];
        }
    }
    std::hint::black_box(touch);

    Ok(PackInfo {
        bytes: bytes.len(),
        files,
        file_bytes,
        payload_sha256: digest_hex,
        immutable: true,
        write_blocked: true,
    })
}

fn open_and_verify(
    path: &Path,
    expected: Option<&str>,
    map_private: bool,
) -> Result<(Mapping, PackInfo), String> {
    let mode = fs::metadata(path)
        .map_err(|err| format!("stat {}: {err}", path.display()))?
        .mode();
    if mode & 0o222 != 0 {
        return Err(format!(
            "pack is not immutable (mode {:o}): {}",
            mode & 0o7777,
            path.display()
        ));
    }
    let write_blocked = OpenOptions::new().write(true).open(path).is_err();
    let mapping = Mapping::new(path, map_private)?;
    let mut info = verify_mapping(&mapping, path, expected)?;
    info.immutable = true;
    info.write_blocked = write_blocked;
    Ok((mapping, info))
}

fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn atomic_write(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("invalid output path: {}", path.display()))?;
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    fs::write(&tmp, contents).map_err(|err| format!("write {}: {err}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|err| format!("rename {}: {err}", path.display()))?;
    Ok(())
}

fn wait_for(path: &Path, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while !path.exists() {
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {}", path.display()));
        }
        thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

fn write_state(
    state_file: &Path,
    app_id: &str,
    pid: u32,
    counter: u64,
    phase: &str,
    pack_digest: &str,
) -> Result<(), String> {
    let body = format!(
        "{{\"schema\":\"ozma.claude_bench.memory.state/1\",\"app_id\":{},\"pid\":{},\"counter\":{},\"phase\":{},\"pack_digest\":{}}}\n",
        json_escape(app_id),
        pid,
        counter,
        json_escape(phase),
        json_escape(pack_digest)
    );
    fs::write(state_file, body).map_err(|err| format!("write {}: {err}", state_file.display()))
}

fn packs_json(held: &[HeldPack]) -> String {
    let mut out = String::from("[");
    for (index, pack) in held.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"path\":{},\"bytes\":{},\"files\":{},\"file_bytes\":{},\"payload_sha256\":{},\"immutable\":{},\"write_blocked\":{}}}",
            json_escape(&pack.path.to_string_lossy()),
            pack.info.bytes,
            pack.info.files,
            pack.info.file_bytes,
            json_escape(&pack.info.payload_sha256),
            pack.info.immutable,
            pack.info.write_blocked
        ));
    }
    out.push(']');
    out
}

#[allow(clippy::too_many_arguments)]
fn worker_json(
    phase: &str,
    app_id: &str,
    pid: u32,
    map_private: bool,
    startup_ms: f64,
    held: &[HeldPack],
    state_path: &Path,
    state_writes: u64,
    repeat_ms: &[f64],
    state_counter: Option<u64>,
) -> String {
    let repeat_items = repeat_ms
        .iter()
        .map(|value| format!("{value:.3}"))
        .collect::<Vec<_>>()
        .join(",");
    let counter = state_counter
        .map(|value| value.to_string())
        .unwrap_or_else(|| "null".to_string());
    format!(
        "{{\"schema\":\"ozma.claude_bench.memory.worker/1\",\"phase\":{},\"app_id\":{},\"pid\":{},\"mapping\":{},\"startup_ms\":{:.3},\"repeat_verify_ok\":true,\"state_dir_clean\":true,\"packs\":{},\"state_path\":{},\"state_writes\":{},\"repeat_ms\":[{}],\"state_counter\":{}}}",
        json_escape(phase),
        json_escape(app_id),
        pid,
        json_escape(if map_private { "private" } else { "shared" }),
        startup_ms,
        packs_json(held),
        json_escape(&state_path.to_string_lossy()),
        state_writes,
        repeat_items,
        counter
    )
}

#[derive(Default)]
struct Args {
    packs: Vec<PathBuf>,
    state_dir: Option<PathBuf>,
    app_id: Option<String>,
    ready_file: Option<PathBuf>,
    repeat_file: Option<PathBuf>,
    repeat_ready_file: Option<PathBuf>,
    release_file: Option<PathBuf>,
    map_private: bool,
    repeats: Option<usize>,
    hold_timeout_ms: Option<u64>,
    expected_sha256: Option<String>,
}

fn take_value<I: Iterator<Item = String>>(it: &mut I, flag: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_args() -> Result<Option<(String, Args)>, String> {
    let mut it = env::args().skip(1);
    let command = match it.next() {
        Some(value) => value,
        None => return Ok(None),
    };
    let mut args = Args::default();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--pack" => args.packs.push(PathBuf::from(take_value(&mut it, &flag)?)),
            "--state-dir" => args.state_dir = Some(PathBuf::from(take_value(&mut it, &flag)?)),
            "--app-id" => args.app_id = Some(take_value(&mut it, &flag)?),
            "--ready-file" => args.ready_file = Some(PathBuf::from(take_value(&mut it, &flag)?)),
            "--repeat-file" => args.repeat_file = Some(PathBuf::from(take_value(&mut it, &flag)?)),
            "--repeat-ready-file" => {
                args.repeat_ready_file = Some(PathBuf::from(take_value(&mut it, &flag)?))
            }
            "--release-file" => {
                args.release_file = Some(PathBuf::from(take_value(&mut it, &flag)?))
            }
            "--map-private" => args.map_private = true,
            "--repeats" => {
                let value = take_value(&mut it, &flag)?;
                args.repeats = Some(
                    value
                        .parse::<usize>()
                        .map_err(|err| format!("invalid --repeats {value:?}: {err}"))?,
                );
            }
            "--hold-timeout-ms" => {
                let value = take_value(&mut it, &flag)?;
                args.hold_timeout_ms = Some(
                    value
                        .parse::<u64>()
                        .map_err(|err| format!("invalid --hold-timeout-ms {value:?}: {err}"))?,
                );
            }
            "--expected-sha256" => args.expected_sha256 = Some(take_value(&mut it, &flag)?),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Some((command, args)))
}

fn required<T>(value: Option<T>, name: &str) -> Result<T, String> {
    value.ok_or_else(|| format!("missing --{name}"))
}

fn cmd_verify(args: Args) -> Result<String, String> {
    let pack = args
        .packs
        .first()
        .ok_or_else(|| "missing --pack".to_string())?;
    let (_mapping, info) =
        open_and_verify(pack, args.expected_sha256.as_deref(), args.map_private)?;
    Ok(format!(
        "{{\"ok\":true,\"pack\":{},\"mapping\":{},\"bytes\":{},\"files\":{},\"file_bytes\":{},\"payload_sha256\":{},\"immutable\":{},\"write_blocked\":{}}}\n",
        json_escape(&pack.to_string_lossy()),
        json_escape(if args.map_private { "private" } else { "shared" }),
        info.bytes,
        info.files,
        info.file_bytes,
        json_escape(&info.payload_sha256),
        info.immutable,
        info.write_blocked
    ))
}

fn cmd_run(args: Args) -> Result<String, String> {
    let t0 = Instant::now();
    let app_id = required(args.app_id.clone(), "app-id")?;
    let state_dir = required(args.state_dir.clone(), "state-dir")?;
    let ready_file = required(args.ready_file.clone(), "ready-file")?;
    let repeat_file = required(args.repeat_file.clone(), "repeat-file")?;
    let repeat_ready_file = required(args.repeat_ready_file.clone(), "repeat-ready-file")?;
    let release_file = required(args.release_file.clone(), "release-file")?;
    if args.packs.is_empty() {
        return Err("missing --pack".to_string());
    }
    let repeats = args.repeats.unwrap_or(3);
    let timeout = Duration::from_millis(args.hold_timeout_ms.unwrap_or(30_000));
    let pid = std::process::id();

    fs::create_dir_all(&state_dir)
        .map_err(|err| format!("create {}: {err}", state_dir.display()))?;
    let existing = fs::read_dir(&state_dir)
        .map_err(|err| format!("read {}: {err}", state_dir.display()))?
        .count();
    if existing != 0 {
        return Err(format!("state dir is not clean: {}", state_dir.display()));
    }
    let state_file = state_dir.join("state.json");
    let mut held = Vec::with_capacity(args.packs.len());
    for path in &args.packs {
        let (mapping, info) = open_and_verify(path, None, args.map_private)?;
        held.push(HeldPack {
            path: path.clone(),
            mapping,
            info,
        });
    }
    let primary_digest = held
        .first()
        .map(|pack| pack.info.payload_sha256.clone())
        .unwrap_or_default();

    let mut counter = 1u64;
    let mut state_writes = 1u64;
    write_state(
        &state_file,
        &app_id,
        pid,
        counter,
        "startup",
        &primary_digest,
    )?;
    let startup_ms = elapsed_ms(t0);
    let ready = worker_json(
        "ready",
        &app_id,
        pid,
        args.map_private,
        startup_ms,
        &held,
        &state_file,
        state_writes,
        &[],
        None,
    );
    atomic_write(&ready_file, &ready)?;
    wait_for(&repeat_file, timeout)?;

    let mut repeat_ms = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let repeat_start = Instant::now();
        for pack in &mut held {
            let (mapping, info) = open_and_verify(&pack.path, None, args.map_private)?;
            pack.mapping = mapping;
            pack.info = info;
        }
        counter += 1;
        state_writes += 1;
        write_state(
            &state_file,
            &app_id,
            pid,
            counter,
            "repeated",
            &primary_digest,
        )?;
        repeat_ms.push(elapsed_ms(repeat_start));
    }
    let repeat_ready = worker_json(
        "repeat_ready",
        &app_id,
        pid,
        args.map_private,
        startup_ms,
        &held,
        &state_file,
        state_writes,
        &repeat_ms,
        Some(counter),
    );
    atomic_write(&repeat_ready_file, &repeat_ready)?;
    wait_for(&release_file, timeout)?;

    counter += 1;
    state_writes += 1;
    write_state(&state_file, &app_id, pid, counter, "final", &primary_digest)?;
    let _ = state_writes;
    Ok(format!(
        "{}\n",
        worker_json(
            "final",
            &app_id,
            pid,
            args.map_private,
            startup_ms,
            &held,
            &state_file,
            state_writes,
            &repeat_ms,
            Some(counter),
        )
    ))
}

fn main() -> ExitCode {
    let result = match parse_args() {
        Ok(None) => {
            eprintln!(
                "usage: claude-bench-memory-worker verify --pack PATH [--expected-sha256 HEX] [--map-private]\n       claude-bench-memory-worker run --pack PATH ... --state-dir DIR --app-id ID --ready-file F --repeat-file F --repeat-ready-file F --release-file F [--repeats N] [--map-private]"
            );
            return ExitCode::from(2);
        }
        Ok(Some((command, args))) => match command.as_str() {
            "verify" => cmd_verify(args).map(|json| print!("{json}")),
            "run" => cmd_run(args).map(|json| print!("{json}")),
            other => Err(format!("unknown command: {other}")),
        },
        Err(err) => Err(err),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(3)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = PathBuf::from("/tmp/opencode")
            .join(format!("ozma-memory-rust-test-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn append_u32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn append_u64(out: &mut Vec<u8>, value: u64) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn build_pack(dir: &Path, entries: &[(&str, &[u8])]) -> (PathBuf, Vec<u8>) {
        let mut payload = Vec::new();
        append_u32(&mut payload, entries.len() as u32);
        for (path, data) in entries {
            append_u32(&mut payload, path.len() as u32);
            payload.extend_from_slice(path.as_bytes());
            append_u64(&mut payload, data.len() as u64);
            payload.extend_from_slice(&sha256(data));
            payload.extend_from_slice(data);
        }
        let digest = sha256(&payload);
        let mut bytes = Vec::with_capacity(HEADER_LEN + payload.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&digest);
        bytes.extend_from_slice(&payload);
        let path = dir.join(format!("{}.pack", to_hex(&digest)));
        fs::write(&path, &bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        (path, bytes)
    }

    fn cleanup(dir: &Path) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o644));
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            to_hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            to_hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn verifies_checksum_addressed_immutable_pack() {
        let dir = temp_dir();
        let (path, _) = build_pack(
            &dir,
            &[
                ("mods/diff/hooks/register.ts", b"export {}\n"),
                ("mods/diff/README.md", b"# diff\n"),
            ],
        );
        let (mapping, info) = open_and_verify(&path, None, false).unwrap();
        assert_eq!(info.files, 2);
        assert_eq!(info.file_bytes, 10 + 7);
        assert!(info.immutable);
        assert_eq!(info.bytes, mapping.len);
        assert_eq!(info.payload_sha256, sha256_payload_hex(&path));
        drop(mapping);
        cleanup(&dir);
    }

    fn sha256_payload_hex(path: &Path) -> String {
        let bytes = fs::read(path).unwrap();
        to_hex(&sha256(&bytes[HEADER_LEN..]))
    }

    #[test]
    fn rejects_tampered_payload() {
        let dir = temp_dir();
        let (path, mut bytes) = build_pack(&dir, &[("mods/a.ts", b"hello world")]);
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&path, &bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        let err = open_and_verify(&path, None, false).unwrap_err();
        assert!(err.contains("payload checksum mismatch"), "{err}");
        cleanup(&dir);
    }

    #[test]
    fn rejects_filename_digest_mismatch() {
        let dir = temp_dir();
        let (path, bytes) = build_pack(&dir, &[("mods/a.ts", b"hello")]);
        let wrong = dir.join(format!("{}.pack", "0".repeat(64)));
        fs::write(&wrong, &bytes).unwrap();
        fs::set_permissions(&wrong, fs::Permissions::from_mode(0o444)).unwrap();
        let err = open_and_verify(&wrong, None, false).unwrap_err();
        assert!(err.contains("filename digest mismatch"), "{err}");
        fs::remove_file(&path).unwrap();
        cleanup(&dir);
    }

    #[test]
    fn rejects_writable_pack() {
        let dir = temp_dir();
        let (path, _) = build_pack(&dir, &[("mods/a.ts", b"hello")]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let err = open_and_verify(&path, None, false).unwrap_err();
        assert!(err.contains("not immutable"), "{err}");
        cleanup(&dir);
    }

    #[test]
    fn rejects_unsafe_entry_path() {
        let dir = temp_dir();
        let (path, _) = build_pack(&dir, &[("../escape.ts", b"x")]);
        let err = open_and_verify(&path, None, false).unwrap_err();
        assert!(err.contains("unsafe entry path"), "{err}");
        cleanup(&dir);
    }
}
