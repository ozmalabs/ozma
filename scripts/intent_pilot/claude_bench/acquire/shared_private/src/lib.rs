//! Offline, dependency-free Node-API addon for checksum-verified read-only
//! memory-mapped resources and private per-session mutable state.
//!
//! The addon declares only the small Node-API ABI surface it uses and links
//! directly against the host libc for `mmap`/`munmap`. Every mutable session
//! object is an independent native object owned by its JS wrapper; there are
//! no global mutable maps or shared counters. Borrowed JS views keep an `Arc`
//! reference to the backing mapping so the mapping survives resource GC until
//! the last view is collected.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_void, CString};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::ptr;
use std::sync::Arc;

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_callback = Option<unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value>;
type napi_finalize = Option<unsafe extern "C" fn(napi_env, *mut c_void, *mut c_void)>;

const NAPI_OK: napi_status = 0;
const NAPI_UNDEFINED: i32 = 0;
const NAPI_NUMBER: i32 = 3;
const NAPI_STRING: i32 = 4;
const NAPI_OBJECT: i32 = 6;
const NAPI_UINT8_ARRAY: i32 = 1;

const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 1;

const RESOURCE_MAGIC: &[u8] = b"OZMA-RESOURCE-V1\n";
const DEFAULT_MAX_VIEW_BYTES: usize = 1024 * 1024;
const HARD_MAX_VIEW_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESOURCE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

const KIND_RESOURCE: u32 = 0x5253_4f31;
const KIND_SESSION: u32 = 0x5345_5331;

#[repr(C)]
struct napi_property_descriptor {
    utf8name: *const c_char,
    name: napi_value,
    method: napi_callback,
    getter: napi_callback,
    setter: napi_callback,
    value: napi_value,
    attributes: i32,
    data: *mut c_void,
}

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

    fn napi_get_cb_info(
        env: napi_env,
        info: napi_callback_info,
        argc: *mut usize,
        argv: *mut napi_value,
        this_arg: *mut napi_value,
        data: *mut *mut c_void,
    ) -> napi_status;
    fn napi_typeof(env: napi_env, value: napi_value, result: *mut i32) -> napi_status;
    fn napi_get_value_double(env: napi_env, value: napi_value, result: *mut f64) -> napi_status;
    fn napi_get_value_string_utf16(
        env: napi_env,
        value: napi_value,
        buf: *mut u16,
        bufsize: usize,
        result: *mut usize,
    ) -> napi_status;
    fn napi_create_string_utf8(
        env: napi_env,
        str_: *const c_char,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_create_double(env: napi_env, value: f64, result: *mut napi_value) -> napi_status;
    fn napi_get_boolean(env: napi_env, value: bool, result: *mut napi_value) -> napi_status;
    fn napi_get_undefined(env: napi_env, result: *mut napi_value) -> napi_status;
    fn napi_create_object(env: napi_env, result: *mut napi_value) -> napi_status;
    fn napi_set_named_property(
        env: napi_env,
        object: napi_value,
        utf8name: *const c_char,
        value: napi_value,
    ) -> napi_status;
    fn napi_create_arraybuffer(
        env: napi_env,
        byte_length: usize,
        data: *mut *mut c_void,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_create_external_arraybuffer(
        env: napi_env,
        data: *mut c_void,
        byte_length: usize,
        finalize_cb: napi_finalize,
        finalize_hint: *mut c_void,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_create_typedarray(
        env: napi_env,
        type_: i32,
        length: usize,
        arraybuffer: napi_value,
        byte_offset: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_wrap(
        env: napi_env,
        js_object: napi_value,
        native_object: *mut c_void,
        finalize_cb: napi_finalize,
        finalize_hint: *mut c_void,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_unwrap(env: napi_env, js_object: napi_value, result: *mut *mut c_void) -> napi_status;
    fn napi_define_properties(
        env: napi_env,
        object: napi_value,
        property_count: usize,
        properties: *const napi_property_descriptor,
    ) -> napi_status;
    fn napi_throw_error(env: napi_env, code: *const c_char, msg: *const c_char) -> napi_status;
}

// ---------------------------------------------------------------------------
// Pure Rust core (unit-testable without Node)
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hex_digest(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn parse_sha256_hex(text: &str) -> Result<[u8; 32], String> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return Err(format!(
            "expected sha256 must be 64 hex characters (got {})",
            bytes.len()
        ));
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let high = hex_nibble(bytes[i * 2])?;
        let low = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (high << 4) | low;
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(format!(
            "expected sha256 contains non-hex character: {}",
            byte as char
        )),
    }
}

fn checked_view_bounds(
    size: usize,
    offset: usize,
    length: usize,
    max_view: usize,
) -> Result<(), String> {
    if length > max_view {
        return Err(format!(
            "view length {length} exceeds maxViewBytes {max_view}"
        ));
    }
    let end = offset
        .checked_add(length)
        .ok_or_else(|| "view range overflow".to_string())?;
    if end > size {
        return Err(format!(
            "view range [{offset}, {end}) out of bounds for resource size {size}"
        ));
    }
    Ok(())
}

fn parse_index_number(value: f64, label: &str) -> Result<usize, String> {
    if value.is_finite() && (0.0..=MAX_SAFE_INTEGER).contains(&value) && value.fract() == 0.0 {
        Ok(value as usize)
    } else {
        Err(format!("{label} must be a nonnegative integer"))
    }
}

// ---------------------------------------------------------------------------
// mmap-backed resource
// ---------------------------------------------------------------------------

struct Mapped {
    ptr: *mut u8,
    len: usize,
    path: String,
    dev: u64,
    ino: u64,
    mode: u32,
}

unsafe impl Send for Mapped {}
unsafe impl Sync for Mapped {}

impl Mapped {
    fn as_slice(&self) -> &[u8] {
        // SAFETY: the mapping is valid for `len` bytes and lives as long as
        // this shared reference to `Mapped`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`len` are the exact mmap region created in
        // `open_resource_impl`, unmapped once when the last Arc is dropped.
        unsafe {
            munmap(self.ptr as *mut c_void, self.len);
        }
    }
}

#[repr(C)]
#[allow(dead_code)]
struct Header {
    kind: u32,
}

#[repr(C)]
struct Resource {
    #[allow(dead_code)]
    header: Header,
    mapped: Arc<Mapped>,
    expected: [u8; 32],
    max_view: usize,
    closed: bool,
}

impl Resource {
    fn verify(&self) -> Result<[u8; 32], String> {
        if self.closed {
            return Err("resource is closed".to_string());
        }
        let actual = sha256(self.mapped.as_slice());
        if actual != self.expected {
            return Err(format!(
                "resource drift detected for {}: expected {}, got {}",
                self.mapped.path,
                hex_digest(&self.expected),
                hex_digest(&actual)
            ));
        }
        Ok(actual)
    }

    fn bounds(&self, offset: usize, length: usize) -> Result<(), String> {
        if self.closed {
            return Err("resource is closed".to_string());
        }
        checked_view_bounds(self.mapped.len, offset, length, self.max_view)
    }
}

fn open_resource_impl(path: &str, expected_hex: &str, max_view: usize) -> Result<Resource, String> {
    if max_view == 0 || max_view > HARD_MAX_VIEW_BYTES {
        return Err(format!(
            "maxViewBytes must be between 1 and {HARD_MAX_VIEW_BYTES}"
        ));
    }
    let expected = parse_sha256_hex(expected_hex)?;
    let file = File::open(path).map_err(|err| format!("cannot open resource {path}: {err}"))?;
    let meta = file
        .metadata()
        .map_err(|err| format!("cannot stat resource {path}: {err}"))?;
    if !meta.is_file() {
        return Err(format!("resource is not a regular file: {path}"));
    }
    let mode = meta.mode() & 0o777;
    if meta.mode() & 0o222 != 0 {
        return Err(format!(
            "resource file must be immutable (mode 0444): {path} (mode {mode:o})"
        ));
    }
    let len_u64 = meta.len();
    if len_u64 < RESOURCE_MAGIC.len() as u64 || len_u64 > MAX_RESOURCE_BYTES {
        return Err(format!(
            "resource size {len_u64} outside supported range [{}..={MAX_RESOURCE_BYTES}]",
            RESOURCE_MAGIC.len()
        ));
    }
    let len = usize::try_from(len_u64).map_err(|_| "resource size overflow".to_string())?;
    // SAFETY: read-only shared mapping of an open regular file.
    let mapped_ptr = unsafe {
        mmap(
            ptr::null_mut(),
            len,
            PROT_READ,
            MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if mapped_ptr.is_null() || mapped_ptr as isize == -1 {
        return Err(format!(
            "mmap failed for {path}: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mapped = Arc::new(Mapped {
        ptr: mapped_ptr as *mut u8,
        len,
        path: path.to_string(),
        dev: meta.dev(),
        ino: meta.ino(),
        mode,
    });
    // The fd is no longer needed once the mapping exists.
    drop(file);
    let slice = mapped.as_slice();
    if !slice.starts_with(RESOURCE_MAGIC) {
        return Err(format!("resource magic mismatch in {path}"));
    }
    let actual = sha256(slice);
    if actual != expected {
        return Err(format!(
            "resource checksum mismatch for {path}: expected {}, got {}",
            hex_digest(&expected),
            hex_digest(&actual)
        ));
    }
    Ok(Resource {
        header: Header {
            kind: KIND_RESOURCE,
        },
        mapped,
        expected,
        max_view,
        closed: false,
    })
}

// ---------------------------------------------------------------------------
// Private mutable per-session state
// ---------------------------------------------------------------------------

#[repr(C)]
struct Session {
    #[allow(dead_code)]
    header: Header,
    owner: String,
    counter: u64,
    marker: u64,
    mutations: u64,
    last_delta: u64,
    closed: bool,
}

impl Session {
    fn new(owner: String) -> Self {
        Self {
            header: Header { kind: KIND_SESSION },
            owner,
            counter: 0,
            marker: 0,
            mutations: 0,
            last_delta: 0,
            closed: false,
        }
    }

    fn ensure_open(&self) -> Result<(), String> {
        if self.closed {
            Err("session is closed".to_string())
        } else {
            Ok(())
        }
    }

    fn bump(&mut self, delta: u64) -> Result<u64, String> {
        self.ensure_open()?;
        self.counter = self
            .counter
            .checked_add(delta)
            .ok_or_else(|| "session counter overflow".to_string())?;
        self.mutations = self
            .mutations
            .checked_add(1)
            .ok_or_else(|| "session mutation counter overflow".to_string())?;
        self.last_delta = delta;
        Ok(self.counter)
    }

    fn set_marker(&mut self, value: u64) -> Result<u64, String> {
        self.ensure_open()?;
        self.marker = value;
        self.mutations = self
            .mutations
            .checked_add(1)
            .ok_or_else(|| "session mutation counter overflow".to_string())?;
        Ok(self.marker)
    }

    fn reset(&mut self) -> Result<(), String> {
        self.ensure_open()?;
        self.counter = 0;
        self.marker = 0;
        self.mutations = 0;
        self.last_delta = 0;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// N-API helpers
// ---------------------------------------------------------------------------

unsafe fn fail(env: napi_env, message: &str) -> napi_value {
    let mut text = message.as_bytes().to_vec();
    text.push(0);
    napi_throw_error(env, ptr::null(), text.as_ptr() as *const c_char);
    ptr::null_mut()
}

unsafe fn fail_with_code(env: napi_env, code: &str, message: &str) -> napi_value {
    let code_c = match CString::new(code) {
        Ok(value) => value,
        Err(_) => CString::new("ERR_NATIVE").unwrap(),
    };
    let mut text = message.as_bytes().to_vec();
    text.push(0);
    napi_throw_error(env, code_c.as_ptr(), text.as_ptr() as *const c_char);
    ptr::null_mut()
}

unsafe fn args(env: napi_env, info: napi_callback_info, out: &mut [napi_value]) -> usize {
    let mut argc = out.len();
    if napi_get_cb_info(
        env,
        info,
        &mut argc,
        out.as_mut_ptr(),
        ptr::null_mut(),
        ptr::null_mut(),
    ) != NAPI_OK
    {
        return 0;
    }
    argc.min(out.len())
}

unsafe fn kind_of(env: napi_env, value: napi_value) -> i32 {
    let mut kind = -1;
    if value.is_null() || napi_typeof(env, value, &mut kind) != NAPI_OK {
        return -1;
    }
    kind
}

unsafe fn number_arg(env: napi_env, value: napi_value, label: &str) -> Result<f64, String> {
    if kind_of(env, value) != NAPI_NUMBER {
        return Err(format!("{label} must be a number"));
    }
    let mut number = 0.0f64;
    if napi_get_value_double(env, value, &mut number) != NAPI_OK {
        return Err(format!("could not read {label}"));
    }
    Ok(number)
}

unsafe fn string_arg(env: napi_env, value: napi_value, label: &str) -> Result<String, String> {
    if kind_of(env, value) != NAPI_STRING {
        return Err(format!("{label} must be a string"));
    }
    let mut length = 0usize;
    if napi_get_value_string_utf16(env, value, ptr::null_mut(), 0, &mut length) != NAPI_OK {
        return Err(format!("could not measure {label}"));
    }
    let mut units = vec![0u16; length + 1];
    let mut written = 0usize;
    if napi_get_value_string_utf16(env, value, units.as_mut_ptr(), units.len(), &mut written)
        != NAPI_OK
    {
        return Err(format!("could not copy {label}"));
    }
    units.truncate(written);
    String::from_utf16(&units).map_err(|_| format!("{label} is not valid UTF-16"))
}

unsafe fn make_double(env: napi_env, value: f64) -> napi_value {
    let mut out: napi_value = ptr::null_mut();
    if napi_create_double(env, value, &mut out) != NAPI_OK {
        return ptr::null_mut();
    }
    out
}

unsafe fn make_bool(env: napi_env, value: bool) -> napi_value {
    let mut out: napi_value = ptr::null_mut();
    if napi_get_boolean(env, value, &mut out) != NAPI_OK {
        return ptr::null_mut();
    }
    out
}

unsafe fn make_string(env: napi_env, text: &str) -> napi_value {
    let mut out: napi_value = ptr::null_mut();
    if napi_create_string_utf8(env, text.as_ptr() as *const c_char, text.len(), &mut out) != NAPI_OK
    {
        return ptr::null_mut();
    }
    out
}

unsafe fn make_object(env: napi_env) -> napi_value {
    let mut out: napi_value = ptr::null_mut();
    if napi_create_object(env, &mut out) != NAPI_OK {
        return ptr::null_mut();
    }
    out
}

unsafe fn set_prop(env: napi_env, object: napi_value, name: *const c_char, value: napi_value) {
    let _ = napi_set_named_property(env, object, name, value);
}

unsafe fn wrap_native(
    env: napi_env,
    object: napi_value,
    native: *mut c_void,
    finalizer: napi_finalize,
) -> bool {
    napi_wrap(
        env,
        object,
        native,
        finalizer,
        ptr::null_mut(),
        ptr::null_mut(),
    ) == NAPI_OK
}

unsafe fn unwrap_typed<T>(
    env: napi_env,
    value: napi_value,
    expected_kind: u32,
    label: &str,
) -> Result<*mut T, String> {
    if kind_of(env, value) != NAPI_OBJECT {
        return Err(format!("expected {label} object"));
    }
    let mut native: *mut c_void = ptr::null_mut();
    if napi_unwrap(env, value, &mut native) != NAPI_OK || native.is_null() {
        return Err(format!("expected {label} object"));
    }
    let header = native as *const Header;
    if (*header).kind != expected_kind {
        return Err(format!("expected {label} object (native type mismatch)"));
    }
    Ok(native as *mut T)
}

unsafe extern "C" fn resource_finalizer(_env: napi_env, data: *mut c_void, _hint: *mut c_void) {
    if !data.is_null() {
        drop(Box::from_raw(data as *mut Resource));
    }
}

unsafe extern "C" fn view_finalizer(_env: napi_env, _data: *mut c_void, hint: *mut c_void) {
    if !hint.is_null() {
        drop(Arc::from_raw(hint as *const Mapped));
    }
}

unsafe extern "C" fn session_finalizer(_env: napi_env, data: *mut c_void, _hint: *mut c_void) {
    if !data.is_null() {
        drop(Box::from_raw(data as *mut Session));
    }
}

// ---------------------------------------------------------------------------
// Resource N-API methods
// ---------------------------------------------------------------------------

unsafe extern "C" fn napi_open_resource(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 3];
    let argc = args(env, info, &mut argv);
    if argc < 2 {
        return fail(
            env,
            "openResource(path, expectedSha256, maxViewBytes?) expects 2 or 3 arguments",
        );
    }
    let path = match string_arg(env, argv[0], "path") {
        Ok(value) => value,
        Err(message) => return fail(env, &message),
    };
    let expected = match string_arg(env, argv[1], "expectedSha256") {
        Ok(value) => value,
        Err(message) => return fail(env, &message),
    };
    let max_view = if argc >= 3 && kind_of(env, argv[2]) != NAPI_UNDEFINED {
        match number_arg(env, argv[2], "maxViewBytes")
            .and_then(|value| parse_index_number(value, "maxViewBytes"))
        {
            Ok(value) => value,
            Err(message) => return fail(env, &message),
        }
    } else {
        DEFAULT_MAX_VIEW_BYTES
    };
    match open_resource_impl(&path, &expected, max_view) {
        Ok(resource) => {
            let object = make_object(env);
            if object.is_null() {
                return fail(env, "could not create resource object");
            }
            let raw = Box::into_raw(Box::new(resource));
            if !wrap_native(env, object, raw as *mut c_void, Some(resource_finalizer)) {
                drop(Box::from_raw(raw));
                return fail(env, "could not wrap resource object");
            }
            object
        }
        Err(message) => fail(env, &message),
    }
}

unsafe extern "C" fn napi_resource_info(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "resourceInfo(resource) expects one argument");
    }
    let resource = match unwrap_typed::<Resource>(env, argv[0], KIND_RESOURCE, "resource") {
        Ok(ptr) => &*ptr,
        Err(message) => return fail(env, &message),
    };
    let object = make_object(env);
    set_prop(
        env,
        object,
        c"path".as_ptr(),
        make_string(env, &resource.mapped.path),
    );
    set_prop(
        env,
        object,
        c"size".as_ptr(),
        make_double(env, resource.mapped.len as f64),
    );
    set_prop(
        env,
        object,
        c"checksum".as_ptr(),
        make_string(env, &hex_digest(&resource.expected)),
    );
    set_prop(env, object, c"mapped".as_ptr(), make_bool(env, true));
    set_prop(
        env,
        object,
        c"closed".as_ptr(),
        make_bool(env, resource.closed),
    );
    set_prop(
        env,
        object,
        c"maxViewBytes".as_ptr(),
        make_double(env, resource.max_view as f64),
    );
    set_prop(
        env,
        object,
        c"inode".as_ptr(),
        make_double(env, resource.mapped.ino as f64),
    );
    set_prop(
        env,
        object,
        c"dev".as_ptr(),
        make_double(env, resource.mapped.dev as f64),
    );
    set_prop(
        env,
        object,
        c"mode".as_ptr(),
        make_string(env, &format!("{:o}", resource.mapped.mode)),
    );
    set_prop(env, object, c"readOnly".as_ptr(), make_bool(env, true));
    object
}

unsafe extern "C" fn napi_resource_verify(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "resourceVerify(resource) expects one argument");
    }
    let resource = match unwrap_typed::<Resource>(env, argv[0], KIND_RESOURCE, "resource") {
        Ok(ptr) => &*ptr,
        Err(message) => return fail(env, &message),
    };
    match resource.verify() {
        Ok(actual) => {
            let object = make_object(env);
            set_prop(env, object, c"ok".as_ptr(), make_bool(env, true));
            set_prop(
                env,
                object,
                c"checksum".as_ptr(),
                make_string(env, &hex_digest(&actual)),
            );
            object
        }
        Err(message) => fail_with_code(env, "ERR_RESOURCE_DRIFT", &message),
    }
}

unsafe fn view_args(
    env: napi_env,
    argv: &[napi_value; 3],
) -> Result<(*mut Resource, usize, usize), String> {
    let resource = unwrap_typed::<Resource>(env, argv[0], KIND_RESOURCE, "resource")?;
    let resource_ref = &*resource;
    let offset_value = number_arg(env, argv[1], "offset")?;
    let length_value = number_arg(env, argv[2], "length")?;
    let offset = parse_index_number(offset_value, "offset")?;
    let length = parse_index_number(length_value, "length")?;
    resource_ref.bounds(offset, length)?;
    Ok((resource, offset, length))
}

unsafe extern "C" fn napi_resource_read(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 3];
    if args(env, info, &mut argv) < 3 {
        return fail(
            env,
            "resourceRead(resource, offset, length) expects three arguments",
        );
    }
    let (resource, offset, length) = match view_args(env, &argv) {
        Ok(parts) => parts,
        Err(message) => return fail_with_code(env, "ERR_OUT_OF_RANGE", &message),
    };
    let mut data: *mut c_void = ptr::null_mut();
    let mut arraybuffer: napi_value = ptr::null_mut();
    if napi_create_arraybuffer(env, length, &mut data, &mut arraybuffer) != NAPI_OK {
        return fail(env, "could not allocate read buffer");
    }
    if length > 0 {
        let resource_ref = &*resource;
        let source = resource_ref.mapped.ptr.add(offset);
        ptr::copy_nonoverlapping(source, data as *mut u8, length);
    }
    let mut view: napi_value = ptr::null_mut();
    if napi_create_typedarray(env, NAPI_UINT8_ARRAY, length, arraybuffer, 0, &mut view) != NAPI_OK {
        return fail(env, "could not create read typed array");
    }
    view
}

unsafe extern "C" fn napi_resource_borrow(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 3];
    if args(env, info, &mut argv) < 3 {
        return fail(
            env,
            "resourceBorrow(resource, offset, length) expects three arguments",
        );
    }
    let (resource, offset, length) = match view_args(env, &argv) {
        Ok(parts) => parts,
        Err(message) => return fail_with_code(env, "ERR_OUT_OF_RANGE", &message),
    };
    let resource_ref = &*resource;
    let mapped = &resource_ref.mapped;
    if length == 0 {
        let mut arraybuffer: napi_value = ptr::null_mut();
        let mut data: *mut c_void = ptr::null_mut();
        if napi_create_arraybuffer(env, 0, &mut data, &mut arraybuffer) != NAPI_OK {
            return fail(env, "could not create empty view");
        }
        let mut view: napi_value = ptr::null_mut();
        if napi_create_typedarray(env, NAPI_UINT8_ARRAY, 0, arraybuffer, 0, &mut view) != NAPI_OK {
            return fail(env, "could not create empty typed array");
        }
        return view;
    }
    let arc = Arc::clone(mapped);
    let hint = Arc::into_raw(arc) as *mut c_void;
    let mut arraybuffer: napi_value = ptr::null_mut();
    let data = mapped.ptr.add(offset) as *mut c_void;
    if napi_create_external_arraybuffer(
        env,
        data,
        length,
        Some(view_finalizer),
        hint,
        &mut arraybuffer,
    ) != NAPI_OK
    {
        drop(Arc::from_raw(hint as *const Mapped));
        return fail(env, "could not create borrowed external view");
    }
    let mut view: napi_value = ptr::null_mut();
    if napi_create_typedarray(env, NAPI_UINT8_ARRAY, length, arraybuffer, 0, &mut view) != NAPI_OK {
        return fail(env, "could not create borrowed typed array");
    }
    view
}

unsafe extern "C" fn napi_resource_close(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "resourceClose(resource) expects one argument");
    }
    let resource = match unwrap_typed::<Resource>(env, argv[0], KIND_RESOURCE, "resource") {
        Ok(ptr) => &mut *ptr,
        Err(message) => return fail(env, &message),
    };
    resource.closed = true;
    let mut out: napi_value = ptr::null_mut();
    let _ = napi_get_undefined(env, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Session N-API methods
// ---------------------------------------------------------------------------

unsafe fn snapshot_value(env: napi_env, session: &Session) -> napi_value {
    let object = make_object(env);
    set_prop(
        env,
        object,
        c"owner".as_ptr(),
        make_string(env, &session.owner),
    );
    set_prop(
        env,
        object,
        c"counter".as_ptr(),
        make_double(env, session.counter as f64),
    );
    set_prop(
        env,
        object,
        c"marker".as_ptr(),
        make_double(env, session.marker as f64),
    );
    set_prop(
        env,
        object,
        c"mutations".as_ptr(),
        make_double(env, session.mutations as f64),
    );
    set_prop(
        env,
        object,
        c"lastDelta".as_ptr(),
        make_double(env, session.last_delta as f64),
    );
    set_prop(
        env,
        object,
        c"closed".as_ptr(),
        make_bool(env, session.closed),
    );
    object
}

unsafe extern "C" fn napi_session_create(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "sessionCreate(owner) expects one argument");
    }
    let owner = match string_arg(env, argv[0], "owner") {
        Ok(value) if !value.is_empty() && value.len() <= 256 => value,
        Ok(_) => return fail(env, "owner must be a nonempty string of at most 256 bytes"),
        Err(message) => return fail(env, &message),
    };
    let object = make_object(env);
    if object.is_null() {
        return fail(env, "could not create session object");
    }
    let raw = Box::into_raw(Box::new(Session::new(owner)));
    if !wrap_native(env, object, raw as *mut c_void, Some(session_finalizer)) {
        drop(Box::from_raw(raw));
        return fail(env, "could not wrap session object");
    }
    object
}

unsafe extern "C" fn napi_session_bump(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 2];
    if args(env, info, &mut argv) < 2 {
        return fail(env, "sessionBump(session, delta) expects two arguments");
    }
    let session = match unwrap_typed::<Session>(env, argv[0], KIND_SESSION, "session") {
        Ok(ptr) => &mut *ptr,
        Err(message) => return fail(env, &message),
    };
    let delta = match number_arg(env, argv[1], "delta")
        .and_then(|value| parse_index_number(value, "delta"))
    {
        Ok(value) => value as u64,
        Err(message) => return fail(env, &message),
    };
    match session.bump(delta) {
        Ok(counter) => make_double(env, counter as f64),
        Err(message) => fail(env, &message),
    }
}

unsafe extern "C" fn napi_session_set_marker(
    env: napi_env,
    info: napi_callback_info,
) -> napi_value {
    let mut argv = [ptr::null_mut(); 2];
    if args(env, info, &mut argv) < 2 {
        return fail(
            env,
            "sessionSetMarker(session, value) expects two arguments",
        );
    }
    let session = match unwrap_typed::<Session>(env, argv[0], KIND_SESSION, "session") {
        Ok(ptr) => &mut *ptr,
        Err(message) => return fail(env, &message),
    };
    let value = match number_arg(env, argv[1], "marker")
        .and_then(|value| parse_index_number(value, "marker"))
    {
        Ok(value) => value as u64,
        Err(message) => return fail(env, &message),
    };
    match session.set_marker(value) {
        Ok(marker) => make_double(env, marker as f64),
        Err(message) => fail(env, &message),
    }
}

unsafe extern "C" fn napi_session_snapshot(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "sessionSnapshot(session) expects one argument");
    }
    let session = match unwrap_typed::<Session>(env, argv[0], KIND_SESSION, "session") {
        Ok(ptr) => &*ptr,
        Err(message) => return fail(env, &message),
    };
    snapshot_value(env, session)
}

unsafe extern "C" fn napi_session_reset(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "sessionReset(session) expects one argument");
    }
    let session = match unwrap_typed::<Session>(env, argv[0], KIND_SESSION, "session") {
        Ok(ptr) => &mut *ptr,
        Err(message) => return fail(env, &message),
    };
    match session.reset() {
        Ok(()) => snapshot_value(env, session),
        Err(message) => fail(env, &message),
    }
}

unsafe extern "C" fn napi_session_close(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "sessionClose(session) expects one argument");
    }
    let session = match unwrap_typed::<Session>(env, argv[0], KIND_SESSION, "session") {
        Ok(ptr) => &mut *ptr,
        Err(message) => return fail(env, &message),
    };
    session.closed = true;
    let mut out: napi_value = ptr::null_mut();
    let _ = napi_get_undefined(env, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Module registration
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn node_api_module_get_api_version_v1() -> i32 {
    8
}

/// Node-API module entry point. The host passes valid N-API handles.
///
/// # Safety
/// `env` and `exports` must be valid N-API handles owned by the calling runtime.
#[no_mangle]
pub unsafe extern "C" fn napi_register_module_v1(env: napi_env, exports: napi_value) -> napi_value {
    macro_rules! method {
        ($name:literal, $func:expr) => {
            napi_property_descriptor {
                utf8name: $name.as_ptr(),
                name: ptr::null_mut(),
                method: Some($func),
                getter: None,
                setter: None,
                value: ptr::null_mut(),
                attributes: 0,
                data: ptr::null_mut(),
            }
        };
    }
    let properties = [
        method!(c"openResource", napi_open_resource),
        method!(c"resourceInfo", napi_resource_info),
        method!(c"resourceVerify", napi_resource_verify),
        method!(c"resourceRead", napi_resource_read),
        method!(c"resourceBorrow", napi_resource_borrow),
        method!(c"resourceClose", napi_resource_close),
        method!(c"sessionCreate", napi_session_create),
        method!(c"sessionBump", napi_session_bump),
        method!(c"sessionSetMarker", napi_session_set_marker),
        method!(c"sessionSnapshot", napi_session_snapshot),
        method!(c"sessionReset", napi_session_reset),
        method!(c"sessionClose", napi_session_close),
    ];
    let _ = napi_define_properties(env, exports, properties.len(), properties.as_ptr());
    exports
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn native_object_layout_has_header_first() {
        assert_eq!(std::mem::offset_of!(Resource, header), 0);
        assert_eq!(std::mem::offset_of!(Session, header), 0);
        assert!(std::mem::size_of::<Header>() >= 4);
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            hex_digest(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_digest(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_digest(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let million_a = vec![b'a'; 1_000_000];
        assert_eq!(
            hex_digest(&sha256(&million_a)),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn hex_parsing_accepts_lower_and_upper_and_rejects_bad_input() {
        let lower = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let upper = lower.to_uppercase();
        assert_eq!(
            parse_sha256_hex(lower).unwrap(),
            parse_sha256_hex(&upper).unwrap()
        );
        assert!(parse_sha256_hex("abc").is_err());
        assert!(parse_sha256_hex(&format!("{lower}0")).is_err());
        assert!(parse_sha256_hex(&"z".repeat(64)).is_err());
    }

    #[test]
    fn view_bounds_are_bounded_and_overflow_safe() {
        assert!(checked_view_bounds(4096, 0, 4096, 4096).is_ok());
        assert!(checked_view_bounds(4096, 4096, 0, 4096).is_ok());
        assert!(checked_view_bounds(4096, 4090, 7, 4096).is_err());
        assert!(checked_view_bounds(4096, 0, 4097, 4096).is_err());
        assert!(checked_view_bounds(4096, 0, 100, 99).is_err());
        assert!(checked_view_bounds(usize::MAX, usize::MAX, 1, 1).is_err());
        assert!(parse_index_number(-1.0, "offset").is_err());
        assert!(parse_index_number(1.5, "offset").is_err());
        assert!(parse_index_number(f64::NAN, "offset").is_err());
        assert_eq!(parse_index_number(42.0, "offset").unwrap(), 42);
    }

    #[test]
    fn sessions_mutate_and_reset_independently() {
        let mut first = Session::new("first".to_string());
        let second = Session::new("second".to_string());
        assert_eq!(first.bump(2).unwrap(), 2);
        assert_eq!(first.bump(3).unwrap(), 5);
        assert_eq!(first.set_marker(99).unwrap(), 99);
        assert_eq!(first.mutations, 3);
        assert_eq!(first.last_delta, 3);
        assert_eq!(second.counter, 0);
        assert_eq!(second.marker, 0);
        assert_eq!(second.mutations, 0);
        first.reset().unwrap();
        assert_eq!(first.counter, 0);
        assert_eq!(first.marker, 0);
        assert_eq!(first.mutations, 0);
        first.closed = true;
        assert!(first.bump(1).is_err());
        assert!(first.reset().is_err());
    }

    fn temp_resource(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = PathBuf::from("/tmp/opencode");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!(
            "shared-private-unit-{tag}-{}-{nanos}.bin",
            std::process::id()
        ))
    }

    #[test]
    fn open_verifies_mmap_digest_and_rejects_drift_and_writable_files() {
        let path = temp_resource("valid");
        let mut content = RESOURCE_MAGIC.to_vec();
        content.extend((0..(128 * 1024)).map(|i| (i % 251) as u8));
        std::fs::write(&path, &content).unwrap();
        let expected = hex_digest(&sha256(&content));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();

        let mut resource = open_resource_impl(path.to_str().unwrap(), &expected, 4096).unwrap();
        assert_eq!(resource.mapped.len, content.len());
        assert_eq!(resource.verify().unwrap(), sha256(&content));
        assert!(resource.bounds(0, 4096).is_ok());
        assert!(resource.bounds(0, 4097).is_err());

        let wrong = "0".repeat(64);
        let err = open_resource_impl(path.to_str().unwrap(), &wrong, 4096)
            .err()
            .unwrap();
        assert!(err.contains("checksum mismatch"), "{err}");

        // Runtime drift: make the backing file writable and flip a byte.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let magic_len = RESOURCE_MAGIC.len() as u64;
            file.seek(SeekFrom::Start(magic_len + 17)).unwrap();
            let mut byte = [0u8; 1];
            file.read_exact(&mut byte).unwrap();
            byte[0] ^= 0xff;
            file.seek(SeekFrom::Start(magic_len + 17)).unwrap();
            file.write_all(&byte).unwrap();
            file.sync_all().unwrap();
        }
        let err = resource.verify().err().unwrap();
        assert!(err.contains("drift detected"), "{err}");
        resource.closed = true;
        assert!(resource.verify().is_err());

        // A writable file is rejected even with the right checksum.
        let err = open_resource_impl(path.to_str().unwrap(), &expected, 4096)
            .err()
            .unwrap();
        assert!(err.contains("immutable"), "{err}");
        std::fs::remove_file(&path).unwrap();
    }
}
