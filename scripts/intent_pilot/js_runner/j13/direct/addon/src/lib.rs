//! Raw Node-API addon for direct owned synthetic reply generation.
//!
//! Exports:
//! * `reply(turn, lines) -> primitive string`
//! * `stats() -> JSON string`
//! * `capabilities() -> JSON string`
//!
//! The reply is generated directly in Rust into one owned ASCII/Latin-1
//! `Box<[u8]>` and exposed with `node_api_create_external_string_latin1`.
//! No file and no intermediate JS string is used. Inputs are strict primitive
//! numbers only; there is no coercion or object interception.

#![allow(non_camel_case_types)]
#![forbid(unsafe_op_in_unsafe_fn)]

use std::ffi::{c_char, c_void};
use std::ptr;

use j13_direct::{
    global_snapshot, record_copied_event, LiveReply, ReplyError, MAX_LINES, MAX_LIVE_BYTES,
    MAX_LIVE_STRINGS, MAX_REPLY_BYTES, MAX_TURN,
};

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_callback = Option<unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value>;
type napi_basic_finalize = Option<unsafe extern "C" fn(napi_env, *mut c_void, *mut c_void)>;

const NAPI_OK: napi_status = 0;
const NAPI_NUMBER: i32 = 3;
const NODE_API_MODULE_VERSION: i32 = 10;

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
    fn node_api_create_external_string_latin1(
        env: napi_env,
        string: *mut c_char,
        length: usize,
        finalize_callback: napi_basic_finalize,
        finalize_hint: *mut c_void,
        result: *mut napi_value,
        copied: *mut bool,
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

fn json_escape_free(snapshot: j13_direct::GlobalSnapshot) -> String {
    format!(
        "{{\"live_bytes\":{},\"live_strings\":{},\"max_live_bytes\":{},\"max_live_strings\":{},\"max_turn\":{},\"max_lines\":{},\"max_reply_bytes\":{},\"total_generated\":{},\"total_generated_bytes\":{},\"total_released\":{},\"copied_events\":{}}}",
        snapshot.live_bytes,
        snapshot.live_strings,
        snapshot.max_live_bytes,
        snapshot.max_live_strings,
        snapshot.max_turn,
        snapshot.max_lines,
        snapshot.max_reply_bytes,
        snapshot.total_generated,
        snapshot.total_generated_bytes,
        snapshot.total_released,
        snapshot.copied_events
    )
}

/// Finalizer for an owned external Latin-1 reply. It only drops the boxed
/// `LiveReply` (freeing the Box<[u8]> and releasing live counters).
unsafe extern "C" fn reply_finalize(_env: napi_env, _data: *mut c_void, hint: *mut c_void) {
    if hint.is_null() {
        return;
    }
    // SAFETY: hint is the Box::into_raw(Box<LiveReply>) pointer from napi_reply,
    // and Node-API invokes this finalizer exactly once for that hint.
    let owned = unsafe { Box::from_raw(hint.cast::<LiveReply>()) };
    drop(owned);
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
    // SAFETY: active callback; argv has capacity for three arguments and argc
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
    // SAFETY: argv[0] and argv[1] are the two callback arguments.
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
    let length = reply.len();
    // SAFETY: the Box<[u8]> allocation stays at this address when LiveReply is
    // moved into the finalizer hint box.
    let pointer = reply.as_ptr().cast::<c_char>().cast_mut();
    let hint = Box::into_raw(Box::new(reply)).cast::<c_void>();
    let mut result: napi_value = ptr::null_mut();
    let mut copied = false;
    // SAFETY: pointer is valid for `length` immutable Latin-1 bytes in a live
    // Box, hint is valid for the finalizer, result/copied are writable.
    let create_status = unsafe {
        node_api_create_external_string_latin1(
            env,
            pointer,
            length,
            Some(reply_finalize),
            hint,
            &mut result,
            &mut copied,
        )
    };
    if create_status != NAPI_OK {
        // SAFETY: reclaim hint because the runtime did not take ownership.
        drop(unsafe { Box::from_raw(hint.cast::<LiveReply>()) });
        // SAFETY: valid env.
        return unsafe { fail(env, "node_api_create_external_string_latin1 failed") };
    }
    if copied {
        // Per Node-API contract, a copied string does not own the finalizer
        // hint; release the owned slice immediately.
        // SAFETY: hint was not retained by the runtime.
        drop(unsafe { Box::from_raw(hint.cast::<LiveReply>()) });
        record_copied_event();
    }
    result
}

unsafe extern "C" fn napi_stats(env: napi_env, _info: napi_callback_info) -> napi_value {
    let json = json_escape_free(global_snapshot());
    // SAFETY: valid env and JSON is well-formed UTF-8.
    unsafe { string_value(env, json.as_bytes()) }
}

unsafe extern "C" fn napi_capabilities(env: napi_env, _info: napi_callback_info) -> napi_value {
    let json = format!(
        "{{\"module_api_version\":{},\"external_string_latin1\":true,\"synthetic_fixture\":\"pty_engine24.synthetic_reply\",\"max_turn\":{},\"max_lines\":{},\"max_reply_bytes\":{},\"max_live_bytes\":{},\"max_live_strings\":{}}}",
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
