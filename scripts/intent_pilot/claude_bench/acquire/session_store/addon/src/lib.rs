//! Owned Node-API addon for `session_store`, using the raw N-API ABI pattern
//! from `claude_bench/resident/native` without generated bindings or runtime
//! dependencies.
//!
//! Plain N-API exports (all functions are synchronous):
//!
//! * `open(path: string) -> number` (positive integer handle)
//! * `append(handle: number, text: string) -> number` (0-based record index)
//! * `count(handle: number) -> number`
//! * `read(handle: number, index: number) -> string` (copies one message)
//! * `meta(handle: number, index: number) -> string` (JSON:
//!   `{"seq":..,"offset":..,"length":..,"sha256":".."}`)
//! * `stats(handle: number) -> string` (JSON:
//!   `{"bytes":..,"records":..,"generation":..,"integrity":"ok|recovered"}`)
//! * `close(handle: number) -> undefined`

#![allow(non_camel_case_types)]

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use session_store::Store;

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_callback = Option<unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value>;

const NAPI_OK: napi_status = 0;
const NAPI_NUMBER: i32 = 3;
const NAPI_STRING: i32 = 4;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);

fn registry() -> &'static Mutex<HashMap<i64, Store>> {
    static STORES: OnceLock<Mutex<HashMap<i64, Store>>> = OnceLock::new();
    STORES.get_or_init(|| Mutex::new(HashMap::new()))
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
        str: *const c_char,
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
}

unsafe fn fail(env: napi_env, message: &str) -> napi_value {
    let mut text = String::with_capacity(message.len() + 1);
    text.push_str(message);
    text.push('\0');
    napi_throw_error(env, ptr::null(), text.as_ptr().cast::<c_char>());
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

unsafe fn number_arg(env: napi_env, value: napi_value) -> Result<f64, &'static str> {
    let mut kind: i32 = -1;
    if napi_typeof(env, value, &mut kind) != NAPI_OK || kind != NAPI_NUMBER {
        return Err("expected numeric argument");
    }
    let mut number = 0.0f64;
    if napi_get_value_double(env, value, &mut number) != NAPI_OK {
        return Err("could not read numeric argument");
    }
    Ok(number)
}

unsafe fn string_arg(env: napi_env, value: napi_value) -> Result<String, &'static str> {
    let mut kind = -1;
    if napi_typeof(env, value, &mut kind) != NAPI_OK || kind != NAPI_STRING {
        return Err("expected string argument");
    }
    let mut length = 0usize;
    if napi_get_value_string_utf16(env, value, ptr::null_mut(), 0, &mut length) != NAPI_OK {
        return Err("could not measure string argument");
    }
    let mut units = vec![0u16; length + 1];
    let mut written = 0usize;
    if napi_get_value_string_utf16(env, value, units.as_mut_ptr(), units.len(), &mut written)
        != NAPI_OK
    {
        return Err("could not copy string argument");
    }
    units.truncate(written);
    String::from_utf16(&units)
        .map_err(|_| "unpaired UTF-16 surrogate is outside the UTF-8 native contract")
}

unsafe fn handle_arg(env: napi_env, value: napi_value) -> Result<i64, &'static str> {
    let number = number_arg(env, value)?;
    if !number.is_finite() || number < 1.0 || number.fract() != 0.0 || number > MAX_SAFE_INTEGER {
        return Err("handle must be a positive safe integer");
    }
    Ok(number as i64)
}

unsafe fn index_arg(env: napi_env, value: napi_value) -> Result<usize, &'static str> {
    let number = number_arg(env, value)?;
    if !number.is_finite() || number < 0.0 || number.fract() != 0.0 || number > MAX_SAFE_INTEGER {
        return Err("index must be a nonnegative safe integer");
    }
    Ok(number as usize)
}

unsafe fn double_value(env: napi_env, value: f64) -> napi_value {
    let mut result: napi_value = ptr::null_mut();
    if napi_create_double(env, value, &mut result) != NAPI_OK {
        return fail(env, "could not create numeric result");
    }
    result
}

unsafe fn string_value(env: napi_env, bytes: &[u8]) -> napi_value {
    let mut result: napi_value = ptr::null_mut();
    if napi_create_string_utf8(
        env,
        bytes.as_ptr().cast::<c_char>(),
        bytes.len(),
        &mut result,
    ) != NAPI_OK
    {
        return fail(env, "could not create string result");
    }
    result
}

unsafe fn undefined_value(env: napi_env) -> napi_value {
    let mut result: napi_value = ptr::null_mut();
    if napi_get_undefined(env, &mut result) != NAPI_OK {
        return fail(env, "could not create undefined result");
    }
    result
}

unsafe extern "C" fn napi_open(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "open(path) expects one argument");
    }
    let path = match string_arg(env, argv[0]) {
        Ok(path) => path,
        Err(message) => return fail(env, message),
    };
    let store = match Store::open(&path) {
        Ok(store) => store,
        Err(error) => return fail(env, &error.to_string()),
    };
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let mut guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => return fail(env, "store registry lock poisoned"),
    };
    guard.insert(handle, store);
    double_value(env, handle as f64)
}

unsafe extern "C" fn napi_append(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 2];
    if args(env, info, &mut argv) < 2 {
        return fail(env, "append(handle, text) expects two arguments");
    }
    let handle = match handle_arg(env, argv[0]) {
        Ok(handle) => handle,
        Err(message) => return fail(env, message),
    };
    let text = match string_arg(env, argv[1]) {
        Ok(text) => text,
        Err(message) => return fail(env, message),
    };
    let mut guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => return fail(env, "store registry lock poisoned"),
    };
    let store = match guard.get_mut(&handle) {
        Some(store) => store,
        None => return fail(env, &format!("unknown handle {handle}")),
    };
    match store.append(&text) {
        Ok(index) => double_value(env, index as f64),
        Err(error) => fail(env, &error.to_string()),
    }
}

unsafe extern "C" fn napi_count(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "count(handle) expects one argument");
    }
    let handle = match handle_arg(env, argv[0]) {
        Ok(handle) => handle,
        Err(message) => return fail(env, message),
    };
    let guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => return fail(env, "store registry lock poisoned"),
    };
    let store = match guard.get(&handle) {
        Some(store) => store,
        None => return fail(env, &format!("unknown handle {handle}")),
    };
    double_value(env, store.count() as f64)
}

unsafe extern "C" fn napi_read(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 2];
    if args(env, info, &mut argv) < 2 {
        return fail(env, "read(handle, index) expects two arguments");
    }
    let handle = match handle_arg(env, argv[0]) {
        Ok(handle) => handle,
        Err(message) => return fail(env, message),
    };
    let index = match index_arg(env, argv[1]) {
        Ok(index) => index,
        Err(message) => return fail(env, message),
    };
    let guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => return fail(env, "store registry lock poisoned"),
    };
    let store = match guard.get(&handle) {
        Some(store) => store,
        None => return fail(env, &format!("unknown handle {handle}")),
    };
    match store.message(index) {
        Ok(message) => string_value(env, message.as_bytes()),
        Err(error) => fail(env, &error.to_string()),
    }
}

unsafe extern "C" fn napi_meta(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 2];
    if args(env, info, &mut argv) < 2 {
        return fail(env, "meta(handle, index) expects two arguments");
    }
    let handle = match handle_arg(env, argv[0]) {
        Ok(handle) => handle,
        Err(message) => return fail(env, message),
    };
    let index = match index_arg(env, argv[1]) {
        Ok(index) => index,
        Err(message) => return fail(env, message),
    };
    let guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => return fail(env, "store registry lock poisoned"),
    };
    let store = match guard.get(&handle) {
        Some(store) => store,
        None => return fail(env, &format!("unknown handle {handle}")),
    };
    match store.meta_json(index) {
        Ok(json) => string_value(env, json.as_bytes()),
        Err(error) => fail(env, &error.to_string()),
    }
}

unsafe extern "C" fn napi_stats(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "stats(handle) expects one argument");
    }
    let handle = match handle_arg(env, argv[0]) {
        Ok(handle) => handle,
        Err(message) => return fail(env, message),
    };
    let guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => return fail(env, "store registry lock poisoned"),
    };
    let store = match guard.get(&handle) {
        Some(store) => store,
        None => return fail(env, &format!("unknown handle {handle}")),
    };
    let json = store.stats_json();
    string_value(env, json.as_bytes())
}

unsafe extern "C" fn napi_close(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 1];
    if args(env, info, &mut argv) < 1 {
        return fail(env, "close(handle) expects one argument");
    }
    let handle = match handle_arg(env, argv[0]) {
        Ok(handle) => handle,
        Err(message) => return fail(env, message),
    };
    let mut guard = match registry().lock() {
        Ok(guard) => guard,
        Err(_) => return fail(env, "store registry lock poisoned"),
    };
    match guard.remove(&handle) {
        Some(store) => {
            drop(guard);
            drop(store);
            undefined_value(env)
        }
        None => fail(env, &format!("unknown handle {handle}")),
    }
}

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
            utf8name: c"append".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_append),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"count".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_count),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"read".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_read),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"meta".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_meta),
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
    let _ = napi_define_properties(env, exports, properties.len(), properties.as_ptr());
    exports
}
