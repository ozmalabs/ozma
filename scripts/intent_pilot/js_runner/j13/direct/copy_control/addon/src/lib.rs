//! Raw Node-API addon: same sibling Rust formatter (`j13_direct::LiveReply`)
//! producing a final owned Box, but copying it immediately into V8 with the
//! stable `napi_create_string_latin1` API and dropping the Box before return.
//!
//! There is no external string, no finalizer, no file backing, and no retained
//! native Box after `reply()` returns. Copy/accounting counters and temporary
//! Box peak are exposed through `stats()`.

#![allow(non_camel_case_types)]
#![forbid(unsafe_op_in_unsafe_fn)]

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use j13_direct::{
    global_snapshot, LiveReply, ReplyError, MAX_LINES, MAX_LIVE_BYTES, MAX_LIVE_STRINGS,
    MAX_REPLY_BYTES, MAX_TURN,
};

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_callback = Option<unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value>;

const NAPI_OK: napi_status = 0;
const NAPI_NUMBER: i32 = 3;
const NODE_API_MODULE_VERSION: i32 = 8;

static COPY_CALLS: AtomicU64 = AtomicU64::new(0);
static COPIED_BYTES: AtomicU64 = AtomicU64::new(0);
static PEAK_TEMP_BOX_BYTES: AtomicI64 = AtomicI64::new(0);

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
    fn napi_create_string_latin1(
        env: napi_env,
        string: *const c_char,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_create_string_utf8(
        env: napi_env,
        string: *const c_char,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_define_properties(
        env: napi_env,
        object: napi_value,
        property_count: usize,
        properties: *const napi_property_descriptor,
    ) -> napi_status;
    fn napi_throw_error(env: napi_env, code: *const c_char, msg: *const c_char) -> napi_status;
    fn napi_throw_type_error(env: napi_env, code: *const c_char, msg: *const c_char)
        -> napi_status;
    fn napi_throw_range_error(
        env: napi_env,
        code: *const c_char,
        msg: *const c_char,
    ) -> napi_status;
}

unsafe fn fail(env: napi_env, message: &str) -> napi_value {
    let mut text = String::with_capacity(message.len() + 1);
    text.push_str(message);
    text.push('\0');
    // SAFETY: text is NUL-terminated and lives through the call.
    unsafe {
        napi_throw_error(env, ptr::null(), text.as_ptr().cast::<c_char>());
    }
    ptr::null_mut()
}

unsafe fn fail_type(env: napi_env, message: &str) -> napi_value {
    let mut text = String::with_capacity(message.len() + 1);
    text.push_str(message);
    text.push('\0');
    // SAFETY: text is NUL-terminated and lives through the call.
    unsafe {
        napi_throw_type_error(env, ptr::null(), text.as_ptr().cast::<c_char>());
    }
    ptr::null_mut()
}

unsafe fn fail_range(env: napi_env, message: &str) -> napi_value {
    let mut text = String::with_capacity(message.len() + 1);
    text.push_str(message);
    text.push('\0');
    // SAFETY: text is NUL-terminated and lives through the call.
    unsafe {
        napi_throw_range_error(env, ptr::null(), text.as_ptr().cast::<c_char>());
    }
    ptr::null_mut()
}

unsafe fn string_value(env: napi_env, bytes: &[u8]) -> napi_value {
    let mut result: napi_value = ptr::null_mut();
    // SAFETY: bytes is readable for its length.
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

fn note_temp_peak(live_bytes: i64) {
    let mut current = PEAK_TEMP_BOX_BYTES.load(Ordering::SeqCst);
    while live_bytes > current {
        match PEAK_TEMP_BOX_BYTES.compare_exchange_weak(
            current,
            live_bytes,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => break,
            Err(next) => current = next,
        }
    }
}

unsafe fn primitive_number(env: napi_env, value: napi_value) -> Result<f64, &'static str> {
    let mut kind: i32 = -1;
    // SAFETY: value is an active callback argument.
    if unsafe { napi_typeof(env, value, &mut kind) } != NAPI_OK || kind != NAPI_NUMBER {
        return Err("expected a primitive number (no coercion)");
    }
    let mut number = 0.0f64;
    // SAFETY: value was just confirmed to be a number.
    if unsafe { napi_get_value_double(env, value, &mut number) } != NAPI_OK {
        return Err("could not read primitive number");
    }
    Ok(number)
}

fn bounded_integer(number: f64, max: u32, message: &'static str) -> Result<u32, &'static str> {
    if !number.is_finite() || number.fract() != 0.0 || number < 0.0 || number > f64::from(max) {
        return Err(message);
    }
    Ok(number as u32)
}

unsafe extern "C" fn napi_reply(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argc = 3usize;
    let mut argv = [ptr::null_mut(); 3];
    // SAFETY: active callback; argv has room for three arguments and argc
    // receives the actual argument count.
    let status = unsafe {
        napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if status != NAPI_OK || argc != 2 {
        // SAFETY: valid env.
        return unsafe {
            fail_type(
                env,
                "reply(turn, lines) expects exactly two primitive integer arguments",
            )
        };
    }
    // SAFETY: argv[0] and argv[1] are the callback arguments.
    let turn_number = match unsafe { primitive_number(env, argv[0]) } {
        Ok(number) => number,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail_type(env, message) };
        }
    };
    // SAFETY: argv[1] is the second callback argument.
    let lines_number = match unsafe { primitive_number(env, argv[1]) } {
        Ok(number) => number,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail_type(env, message) };
        }
    };
    let turn = match bounded_integer(turn_number, MAX_TURN, "turn must be an integer in 0..=9999") {
        Ok(turn) => turn,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail_range(env, message) };
        }
    };
    let lines = match bounded_integer(
        lines_number,
        MAX_LINES,
        "lines must be an integer in 0..=1000",
    ) {
        Ok(lines) => lines,
        Err(message) => {
            // SAFETY: valid env.
            return unsafe { fail_range(env, message) };
        }
    };
    let reply = match LiveReply::generate(turn, lines) {
        Ok(reply) => reply,
        Err(ReplyError::Invalid(message) | ReplyError::Capacity(message)) => {
            // SAFETY: valid env.
            return unsafe { fail_range(env, message) };
        }
    };
    // SAFETY: snapshot reads atomics only; this is the temporary owned Box
    // backing while it is live before the synchronous V8 copy.
    let snapshot = global_snapshot();
    note_temp_peak(snapshot.live_bytes);
    let length = reply.len();
    // SAFETY: the Box<[u8]> allocation is immutable and valid for `length`
    // bytes until `reply` is dropped below.
    let pointer = reply.as_ptr().cast::<c_char>();
    let mut result: napi_value = ptr::null_mut();
    // SAFETY: stable N-API copies the Latin-1 bytes synchronously into V8
    // before returning; no pointer is retained.
    let create_status = unsafe { napi_create_string_latin1(env, pointer, length, &mut result) };
    // Release the owned Box immediately after the synchronous V8 copy.
    drop(reply);
    if create_status != NAPI_OK {
        // SAFETY: valid env.
        return unsafe { fail(env, "napi_create_string_latin1 failed") };
    }
    COPY_CALLS.fetch_add(1, Ordering::SeqCst);
    COPIED_BYTES.fetch_add(length as u64, Ordering::SeqCst);
    result
}

unsafe extern "C" fn napi_stats(env: napi_env, _info: napi_callback_info) -> napi_value {
    let snapshot = global_snapshot();
    let peak_temp = PEAK_TEMP_BOX_BYTES.load(Ordering::SeqCst);
    let json = format!(
        "{{\"live_box_bytes\":{},\"live_box_strings\":{},\"peak_temp_box_bytes\":{},\"copy_calls\":{},\"total_copied_bytes\":{},\"total_generated\":{},\"total_generated_bytes\":{},\"total_released\":{},\"copied_events\":{},\"max_live_bytes\":{},\"max_turn\":{},\"max_lines\":{},\"max_reply_bytes\":{}}}",
        snapshot.live_bytes,
        snapshot.live_strings,
        peak_temp,
        COPY_CALLS.load(Ordering::SeqCst),
        COPIED_BYTES.load(Ordering::SeqCst),
        snapshot.total_generated,
        snapshot.total_generated_bytes,
        snapshot.total_released,
        snapshot.copied_events,
        snapshot.max_live_bytes,
        snapshot.max_turn,
        snapshot.max_lines,
        snapshot.max_reply_bytes
    );
    // SAFETY: valid env and JSON is well-formed UTF-8.
    unsafe { string_value(env, json.as_bytes()) }
}

unsafe extern "C" fn napi_capabilities(env: napi_env, _info: napi_callback_info) -> napi_value {
    let json = format!(
        "{{\"module_api_version\":{},\"copy_api\":\"napi_create_string_latin1\",\"copied_into_v8\":true,\"external_string\":false,\"file_backing\":false,\"sibling_formatter\":\"j13_direct\",\"synthetic_fixture\":\"pty_engine24.synthetic_reply\",\"max_turn\":{},\"max_lines\":{},\"max_reply_bytes\":{},\"max_live_bytes\":{},\"max_live_strings\":{}}}",
        NODE_API_MODULE_VERSION,
        MAX_TURN,
        MAX_LINES,
        MAX_REPLY_BYTES,
        MAX_LIVE_BYTES,
        MAX_LIVE_STRINGS
    );
    // SAFETY: valid env and JSON is well-formed UTF-8.
    unsafe { string_value(env, json.as_bytes()) }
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
    let properties = [
        napi_property_descriptor {
            utf8name: c"reply".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_reply),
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
            utf8name: c"capabilities".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_capabilities),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
    ];
    // SAFETY: exports is a valid object for the active env and descriptors are
    // valid for the call.
    let _ = unsafe { napi_define_properties(env, exports, properties.len(), properties.as_ptr()) };
    exports
}
