//! Raw Node-API addon for bounded sealed-memfd external UTF-16 strings.
//!
//! Plain N-API exports (all synchronous):
//!
//! * `open(path: string) -> number` (copies private fixture into sealed memfd)
//! * `external(handle, offsetUnits, lengthUnits) -> string`
//! * `fromString(value: string) -> string` (copies primitive into sealed memfd;
//!   returns the original primitive unchanged on capacity/runtime fallback)
//! * `stats(handle) -> string` (JSON snapshot)
//! * `global_stats() -> string` (JSON snapshot)
//! * `capabilities() -> string` (JSON limits and module API version)
//! * `close(handle) -> undefined`
//!
//! No bindings generator, runtime dependency, writable view, object wrapper, or
//! application hook is used. Returned values are ordinary JS primitive strings
//! created with `node_api_create_external_string_utf16`.

#![allow(non_camel_case_types)]
#![forbid(unsafe_op_in_unsafe_fn)]

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use strings_residency::{
    Backing, BackingError, MAX_BACKING_BYTES, MAX_LIVE_BACKINGS, MAX_LIVE_SEALED_BYTES,
    MAX_RANGE_UNITS,
};

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_callback = Option<unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value>;
type napi_basic_finalize = Option<unsafe extern "C" fn(napi_env, *mut c_void, *mut c_void)>;

const NAPI_OK: napi_status = 0;
const NAPI_NUMBER: i32 = 3;
const NAPI_STRING: i32 = 4;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const NODE_API_MODULE_VERSION: i32 = 10;

static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);

struct HandleEntry {
    env: usize,
    backing: Arc<Backing>,
}

fn registry() -> &'static Mutex<HashMap<i64, HandleEntry>> {
    static BACKINGS: OnceLock<Mutex<HashMap<i64, HandleEntry>>> = OnceLock::new();
    BACKINGS.get_or_init(|| Mutex::new(HashMap::new()))
}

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
        string: *const c_char,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_create_double(env: napi_env, value: f64, result: *mut napi_value) -> napi_status;
    fn napi_get_undefined(env: napi_env, result: *mut napi_value) -> napi_status;
    fn napi_define_properties(
        env: napi_env,
        object: napi_value,
        property_count: usize,
        properties: *const napi_property_descriptor,
    ) -> napi_status;
    fn napi_throw_error(env: napi_env, code: *const c_char, msg: *const c_char) -> napi_status;
    fn napi_throw_type_error(env: napi_env, code: *const c_char, msg: *const c_char)
        -> napi_status;
    fn node_api_create_external_string_utf16(
        env: napi_env,
        string: *mut u16,
        length: usize,
        finalize_callback: napi_basic_finalize,
        finalize_hint: *mut c_void,
        result: *mut napi_value,
        copied: *mut bool,
    ) -> napi_status;
    fn napi_add_env_cleanup_hook(
        env: napi_env,
        fun: Option<unsafe extern "C" fn(*mut c_void)>,
        arg: *mut c_void,
    ) -> napi_status;
}

unsafe fn fail(env: napi_env, message: &str) -> napi_value {
    let mut text = String::with_capacity(message.len() + 1);
    text.push_str(message);
    text.push('\0');
    // SAFETY: `text` is NUL-terminated and lives until the call returns.
    unsafe {
        napi_throw_error(env, ptr::null(), text.as_ptr().cast::<c_char>());
    }
    ptr::null_mut()
}

unsafe fn fail_type(env: napi_env, message: &str) -> napi_value {
    let mut text = String::with_capacity(message.len() + 1);
    text.push_str(message);
    text.push('\0');
    // SAFETY: `text` is NUL-terminated and lives until the call returns.
    unsafe {
        napi_throw_type_error(env, ptr::null(), text.as_ptr().cast::<c_char>());
    }
    ptr::null_mut()
}

unsafe fn args(env: napi_env, info: napi_callback_info, out: &mut [napi_value]) -> usize {
    let mut argc = out.len();
    // SAFETY: the callback info and output slice belong to the active N-API
    // callback; argv has room for out.len() values.
    let status = unsafe {
        napi_get_cb_info(
            env,
            info,
            &mut argc,
            out.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if status != NAPI_OK {
        return 0;
    }
    argc.min(out.len())
}

unsafe fn number_arg(env: napi_env, value: napi_value) -> Result<f64, &'static str> {
    let mut kind: i32 = -1;
    // SAFETY: `value` is an argument from the active callback.
    let status = unsafe { napi_typeof(env, value, &mut kind) };
    if status != NAPI_OK || kind != NAPI_NUMBER {
        return Err("expected numeric argument");
    }
    let mut number = 0.0f64;
    // SAFETY: value was just confirmed to be a number.
    if unsafe { napi_get_value_double(env, value, &mut number) } != NAPI_OK {
        return Err("could not read numeric argument");
    }
    Ok(number)
}

unsafe fn string_arg(env: napi_env, value: napi_value) -> Result<String, &'static str> {
    let mut kind: i32 = -1;
    // SAFETY: `value` is an argument from the active callback.
    let status = unsafe { napi_typeof(env, value, &mut kind) };
    if status != NAPI_OK || kind != NAPI_STRING {
        return Err("expected string argument");
    }
    let mut length = 0usize;
    // SAFETY: value was just confirmed to be a string; null buffer measures it.
    if unsafe { napi_get_value_string_utf16(env, value, ptr::null_mut(), 0, &mut length) }
        != NAPI_OK
    {
        return Err("could not measure string argument");
    }
    if length > 16 * 1024 {
        return Err("path argument exceeds 16 Ki code units");
    }
    let mut units = vec![0u16; length + 1];
    let mut written = 0usize;
    // SAFETY: units has length + 1 entries; N-API writes at most that many.
    if unsafe {
        napi_get_value_string_utf16(env, value, units.as_mut_ptr(), units.len(), &mut written)
    } != NAPI_OK
    {
        return Err("could not copy string argument");
    }
    units.truncate(written);
    String::from_utf16(&units).map_err(|_| "path contains an unpaired UTF-16 surrogate")
}

unsafe fn handle_arg(env: napi_env, value: napi_value) -> Result<i64, &'static str> {
    // SAFETY: forwarded to the argument helper.
    let number = unsafe { number_arg(env, value) }?;
    if !number.is_finite() || number < 1.0 || number.fract() != 0.0 || number > MAX_SAFE_INTEGER {
        return Err("handle must be a positive safe integer");
    }
    Ok(number as i64)
}

unsafe fn unit_arg(
    env: napi_env,
    value: napi_value,
    what: &'static str,
) -> Result<usize, &'static str> {
    // SAFETY: forwarded to the argument helper.
    let number = unsafe { number_arg(env, value) }?;
    if !number.is_finite() || number < 0.0 || number.fract() != 0.0 || number > MAX_SAFE_INTEGER {
        return Err(what);
    }
    usize::try_from(number as u64).map_err(|_| what)
}

unsafe fn double_value(env: napi_env, value: f64) -> napi_value {
    let mut result: napi_value = ptr::null_mut();
    // SAFETY: valid env and output pointer.
    if unsafe { napi_create_double(env, value, &mut result) } != NAPI_OK {
        // SAFETY: valid env.
        return unsafe { fail(env, "could not create numeric result") };
    }
    result
}

unsafe fn string_value(env: napi_env, bytes: &[u8]) -> napi_value {
    let mut result: napi_value = ptr::null_mut();
    // SAFETY: bytes is readable for its length and need not be NUL-terminated.
    if unsafe {
        napi_create_string_utf8(
            env,
            bytes.as_ptr().cast::<c_char>(),
            bytes.len(),
            &mut result,
        )
    } != NAPI_OK
    {
        // SAFETY: valid env.
        return unsafe { fail(env, "could not create string result") };
    }
    result
}

unsafe fn undefined_value(env: napi_env) -> napi_value {
    let mut result: napi_value = ptr::null_mut();
    // SAFETY: valid env and output pointer.
    if unsafe { napi_get_undefined(env, &mut result) } != NAPI_OK {
        // SAFETY: valid env.
        return unsafe { fail(env, "could not create undefined result") };
    }
    result
}

fn error_message(error: &BackingError) -> String {
    error.to_string()
}

/// Finalizer called by V8 when an external string resource is disposed.
///
/// The callback runs only on the resource's owning runtime/GC path. It makes
/// no N-API calls: it drops the boxed `Arc<Backing>` and updates atomics only.
unsafe extern "C" fn string_finalize(_env: napi_env, _data: *mut c_void, hint: *mut c_void) {
    if hint.is_null() {
        return;
    }
    // SAFETY: hint is the Box::into_raw pointer created in external/fromString
    // and Node-API calls this finalizer exactly once for that hint.
    let arc = unsafe { Box::from_raw(hint.cast::<Arc<Backing>>()) };
    arc.note_finalized();
    drop(arc);
}

unsafe extern "C" fn cleanup_env(arg: *mut c_void) {
    let env_key = arg as usize;
    if env_key == 0 {
        return;
    }
    if let Ok(mut guard) = registry().lock() {
        let mut removed = Vec::new();
        guard.retain(|_, entry| {
            if entry.env == env_key {
                removed.push(Arc::clone(&entry.backing));
                false
            } else {
                true
            }
        });
        drop(guard);
        // Dropping outside the registry lock unmaps backings whose last owner
        // was a handle in this environment.
        drop(removed);
    }
}

unsafe extern "C" fn napi_open(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    // SAFETY: active callback arguments.
    if unsafe { args(env, info, &mut argv) } < 1 {
        // SAFETY: valid env.
        return unsafe { fail(env, "open(path) expects one argument") };
    }
    // SAFETY: argv[0] is the first callback argument.
    let path = match unsafe { string_arg(env, argv[0]) } {
        Ok(path) => path,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail(env, message) };
        }
    };
    let mut guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => {
            // SAFETY: valid env.
            return unsafe { fail(env, "backing registry lock poisoned") };
        }
    };
    if guard.len() >= MAX_LIVE_BACKINGS {
        // SAFETY: valid env.
        return unsafe { fail(env, "too many open backing handles") };
    }
    let backing = match Backing::open(Path::new(&path)) {
        Ok(backing) => backing,
        Err(error) => {
            // SAFETY: valid env.
            return unsafe { fail(env, &error_message(&error)) };
        }
    };
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    guard.insert(
        handle,
        HandleEntry {
            env: env as usize,
            backing,
        },
    );
    drop(guard);
    // SAFETY: valid env.
    unsafe { double_value(env, handle as f64) }
}

unsafe extern "C" fn napi_external(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 3];
    // SAFETY: active callback arguments.
    if unsafe { args(env, info, &mut argv) } < 3 {
        // SAFETY: valid env.
        return unsafe {
            fail(
                env,
                "external(handle, offsetUnits, lengthUnits) expects three arguments",
            )
        };
    }
    // SAFETY: callback arguments at indexes 0..=2.
    let handle = match unsafe { handle_arg(env, argv[0]) } {
        Ok(handle) => handle,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail(env, message) };
        }
    };
    // SAFETY: callback argument.
    let offset = match unsafe {
        unit_arg(
            env,
            argv[1],
            "offset must be a nonnegative safe integer number of UTF-16 units",
        )
    } {
        Ok(offset) => offset,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail(env, message) };
        }
    };
    // SAFETY: callback argument.
    let length = match unsafe {
        unit_arg(
            env,
            argv[2],
            "length must be a nonnegative safe integer number of UTF-16 units",
        )
    } {
        Ok(length) => length,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail(env, message) };
        }
    };

    let backing = {
        let guard = match registry().lock() {
            Ok(guard) => guard,
            Err(_) => {
                // SAFETY: valid env.
                return unsafe { fail(env, "backing registry lock poisoned") };
            }
        };
        match guard.get(&handle) {
            Some(entry) => Arc::clone(&entry.backing),
            None => {
                drop(guard);
                // SAFETY: valid env.
                return unsafe { fail(env, &format!("unknown handle {handle}")) };
            }
        }
    };

    // SAFETY: `backing` is alive for the call; `range_ptr` validates bounds and
    // returns a pointer into the sealed read-only mapping. We only hand it to
    // N-API as a read-only source cast to the C API's non-const parameter.
    let pointer = match unsafe { backing.range_ptr(offset, length) } {
        Ok(pointer) => pointer,
        Err(error) => {
            // SAFETY: valid env.
            return unsafe { fail(env, &error_message(&error)) };
        }
    };

    let hint = Box::into_raw(Box::new(Arc::clone(&backing))).cast::<c_void>();
    let mut result: napi_value = ptr::null_mut();
    let mut copied = false;
    // SAFETY: pointer is valid for length u16 units in a live sealed mapping,
    // hint is a valid heap pointer for the finalizer, result/copied writable.
    let status = unsafe {
        node_api_create_external_string_utf16(
            env,
            pointer.cast_mut(),
            length,
            Some(string_finalize),
            hint,
            &mut result,
            &mut copied,
        )
    };
    if status != NAPI_OK {
        // SAFETY: reclaim the hint because the runtime did not take ownership.
        drop(unsafe { Box::from_raw(hint.cast::<Arc<Backing>>()) });
        // SAFETY: valid env.
        return unsafe { fail(env, "node_api_create_external_string_utf16 failed") };
    }
    backing.note_attempt(length, copied);
    if copied {
        // Per Node-API contract, a copied string does not own the finalizer hint.
        // SAFETY: hint was not retained by the runtime.
        drop(unsafe { Box::from_raw(hint.cast::<Arc<Backing>>()) });
    }
    result
}

unsafe extern "C" fn napi_from_string(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    // SAFETY: active callback arguments.
    if unsafe { args(env, info, &mut argv) } < 1 {
        // SAFETY: valid env.
        return unsafe { fail_type(env, "fromString(value) expects one primitive string") };
    }
    let original = argv[0];
    let mut kind: i32 = -1;
    // SAFETY: original is the active callback argument.
    if unsafe { napi_typeof(env, original, &mut kind) } != NAPI_OK || kind != NAPI_STRING {
        // Do not coerce or intercept arbitrary objects/values.
        // SAFETY: valid env.
        return unsafe { fail_type(env, "fromString expects a primitive string") };
    }
    strings_residency::record_from_string_call();
    let mut length = 0usize;
    // SAFETY: input was just confirmed to be a string; null buffer measures it.
    if unsafe { napi_get_value_string_utf16(env, original, ptr::null_mut(), 0, &mut length) }
        != NAPI_OK
    {
        strings_residency::record_from_string_fallback_error();
        return original;
    }
    if length == 0 {
        strings_residency::record_from_string_empty();
        return original;
    }
    let bytes = match length
        .checked_mul(2)
        .filter(|value| *value <= MAX_BACKING_BYTES && length <= MAX_RANGE_UNITS)
    {
        Some(value) => value,
        None => {
            strings_residency::record_from_string_fallback_capacity();
            return original;
        }
    };
    // Fast fail-safe precheck before allocating the bounded UTF-16 temporary
    // copy. Backing::from_utf16 reserves atomically again for concurrency.
    if !strings_residency::has_capacity(bytes) {
        strings_residency::record_from_string_fallback_capacity();
        return original;
    }
    let mut units = vec![0u16; length + 1];
    let mut written = 0usize;
    // SAFETY: units has length + 1 entries; N-API writes at most that many.
    if unsafe {
        napi_get_value_string_utf16(env, original, units.as_mut_ptr(), units.len(), &mut written)
    } != NAPI_OK
        || written != length
    {
        strings_residency::record_from_string_fallback_error();
        return original;
    }
    units.truncate(length);
    let backing = match Backing::from_utf16(&units) {
        Ok(backing) => backing,
        Err(BackingError::Capacity(_)) => {
            strings_residency::record_from_string_fallback_capacity();
            return original;
        }
        Err(_) => {
            strings_residency::record_from_string_fallback_error();
            return original;
        }
    };
    drop(units);
    // SAFETY: backing is alive and range validation is within its mapping.
    let pointer = match unsafe { backing.range_ptr(0, length) } {
        Ok(pointer) => pointer,
        Err(_) => {
            strings_residency::record_from_string_fallback_error();
            return original;
        }
    };
    let hint = Box::into_raw(Box::new(Arc::clone(&backing))).cast::<c_void>();
    let mut result: napi_value = ptr::null_mut();
    let mut copied = false;
    // SAFETY: pointer is valid for length u16 units in a live sealed mapping,
    // hint is a valid heap pointer for the finalizer, result/copied writable.
    let status = unsafe {
        node_api_create_external_string_utf16(
            env,
            pointer.cast_mut(),
            length,
            Some(string_finalize),
            hint,
            &mut result,
            &mut copied,
        )
    };
    if status != NAPI_OK {
        // SAFETY: reclaim the hint because the runtime did not take ownership.
        drop(unsafe { Box::from_raw(hint.cast::<Arc<Backing>>()) });
        strings_residency::record_from_string_fallback_error();
        return original;
    }
    backing.note_attempt(length, copied);
    if copied {
        // SAFETY: per Node-API contract a copied string does not own the hint.
        drop(unsafe { Box::from_raw(hint.cast::<Arc<Backing>>()) });
        strings_residency::record_from_string_fallback_error();
        return original;
    }
    strings_residency::record_from_string_external(bytes);
    result
}

unsafe extern "C" fn napi_stats(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    // SAFETY: active callback arguments.
    if unsafe { args(env, info, &mut argv) } < 1 {
        // SAFETY: valid env.
        return unsafe { fail(env, "stats(handle) expects one argument") };
    }
    // SAFETY: callback argument.
    let handle = match unsafe { handle_arg(env, argv[0]) } {
        Ok(handle) => handle,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail(env, message) };
        }
    };
    let guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => {
            // SAFETY: valid env.
            return unsafe { fail(env, "backing registry lock poisoned") };
        }
    };
    let snapshot = match guard.get(&handle) {
        Some(entry) => entry.backing.snapshot(),
        None => {
            drop(guard);
            // SAFETY: valid env.
            return unsafe { fail(env, &format!("unknown handle {handle}")) };
        }
    };
    drop(guard);
    let json = format!(
        "{{\"handle\":{},\"bytes\":{},\"units\":{},\"sealed\":{},\"seals\":{},\"sealed_copy_bytes\":{},\"strings\":{},\"external\":{},\"copied\":{},\"copied_units\":{},\"finalized\":{},\"live\":{}}}",
        handle,
        snapshot.bytes,
        snapshot.units,
        snapshot.sealed,
        snapshot.seals,
        snapshot.sealed_copy_bytes,
        snapshot.strings,
        snapshot.external,
        snapshot.copied,
        snapshot.copied_units,
        snapshot.finalized,
        snapshot.live
    );
    // SAFETY: valid env and JSON is well-formed UTF-8.
    unsafe { string_value(env, json.as_bytes()) }
}

unsafe extern "C" fn napi_global_stats(env: napi_env, _info: napi_callback_info) -> napi_value {
    let open_handles = match registry().lock() {
        Ok(guard) => guard.len(),
        Err(_) => {
            // SAFETY: valid env.
            return unsafe { fail(env, "backing registry lock poisoned") };
        }
    };
    let snapshot = strings_residency::global_snapshot();
    let json = format!(
        "{{\"open_handles\":{},\"live_backings\":{},\"mapped_bytes\":{},\"total_backings\":{},\"unmapped_backings\":{},\"sealed_copy_bytes\":{},\"strings\":{},\"external\":{},\"copied\":{},\"copied_units\":{},\"finalized\":{},\"live_external\":{},\"from_string_calls\":{},\"from_string_external\":{},\"from_string_fallbacks_capacity\":{},\"from_string_fallbacks_error\":{},\"from_string_empty\":{},\"from_string_copied_bytes\":{}}}",
        open_handles,
        snapshot.live_backings,
        snapshot.mapped_bytes,
        snapshot.total_backings,
        snapshot.unmapped_backings,
        snapshot.sealed_copy_bytes,
        snapshot.strings,
        snapshot.external,
        snapshot.copied,
        snapshot.copied_units,
        snapshot.finalized,
        snapshot.live_external,
        snapshot.from_string_calls,
        snapshot.from_string_external,
        snapshot.from_string_fallbacks_capacity,
        snapshot.from_string_fallbacks_error,
        snapshot.from_string_empty,
        snapshot.from_string_copied_bytes
    );
    // SAFETY: valid env and JSON is well-formed UTF-8.
    unsafe { string_value(env, json.as_bytes()) }
}

unsafe extern "C" fn napi_capabilities(env: napi_env, _info: napi_callback_info) -> napi_value {
    let json = format!(
        "{{\"module_api_version\":{},\"external_string_utf16\":true,\"sealed_memfd\":true,\"required_seals\":{},\"max_backing_bytes\":{},\"max_range_units\":{},\"max_live_sealed_bytes\":{},\"max_live_backings\":{}}}",
        NODE_API_MODULE_VERSION,
        strings_residency::REQUIRED_SEALS,
        MAX_BACKING_BYTES,
        MAX_RANGE_UNITS,
        MAX_LIVE_SEALED_BYTES,
        MAX_LIVE_BACKINGS
    );
    // SAFETY: valid env and JSON is well-formed UTF-8.
    unsafe { string_value(env, json.as_bytes()) }
}

unsafe extern "C" fn napi_close(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    // SAFETY: active callback arguments.
    if unsafe { args(env, info, &mut argv) } < 1 {
        // SAFETY: valid env.
        return unsafe { fail(env, "close(handle) expects one argument") };
    }
    // SAFETY: callback argument.
    let handle = match unsafe { handle_arg(env, argv[0]) } {
        Ok(handle) => handle,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail(env, message) };
        }
    };
    let removed = match registry().lock() {
        Ok(mut guard) => guard.remove(&handle),
        Err(_) => {
            // SAFETY: valid env.
            return unsafe { fail(env, "backing registry lock poisoned") };
        }
    };
    match removed {
        Some(entry) => {
            drop(entry);
            // SAFETY: valid env.
            unsafe { undefined_value(env) }
        }
        None => {
            // SAFETY: valid env.
            unsafe { fail(env, &format!("unknown handle {handle}")) }
        }
    }
}

#[no_mangle]
pub extern "C" fn node_api_module_get_api_version_v1() -> i32 {
    NODE_API_MODULE_VERSION
}

/// Node-API module entry point.
///
/// # Safety
/// `env` and `exports` must be valid N-API handles owned by the calling runtime.
#[no_mangle]
pub unsafe extern "C" fn napi_register_module_v1(env: napi_env, exports: napi_value) -> napi_value {
    // SAFETY: env is valid for this module initialization; the cleanup hook
    // removes this environment's handles without calling into JS.
    let _ = unsafe { napi_add_env_cleanup_hook(env, Some(cleanup_env), env.cast::<c_void>()) };
    let properties = [
        napi_property_descriptor {
            utf8name: c"open".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_open),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"external".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_external),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"fromString".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_from_string),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"stats".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_stats),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"global_stats".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_global_stats),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"capabilities".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_capabilities),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"close".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_close),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
    ];
    // SAFETY: exports is a valid object for the active env and properties are
    // static descriptors valid for the duration of the call.
    let _ = unsafe { napi_define_properties(env, exports, properties.len(), properties.as_ptr()) };
    exports
}
