//! Tiny raw Node-API addon exposing explicit glibc allocator diagnostics.
//!
//! Synchronous exports:
//!   * `glibcInfo() -> object` (glibc version / availability / ABI sizes)
//!   * `mallinfo2() -> object` (glibc `struct mallinfo2`, ten nonnegative
//!     size counters)
//!   * `malloc_trim(pad) -> number` (raw glibc `malloc_trim` return code)
//!
//! Nothing runs at module load or process exit. The preload/runner decides
//! whether and when to call these functions; normal application use does not
//! load this addon.
//!
//! Raw N-API symbols are resolved by the embedding Node runtime at dlopen;
//! glibc symbols are resolved from libc (glibc 2.33+ provides mallinfo2).

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr;

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_callback = Option<unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value>;

const NAPI_OK: napi_status = 0;
const NAPI_NUMBER: i32 = 3;
const NODE_API_MODULE_VERSION: i32 = 10;

#[repr(C)]
#[derive(Clone, Copy)]
struct Mallinfo2 {
    arena: usize,
    ordblks: usize,
    smblks: usize,
    hblks: usize,
    hblkhd: usize,
    usmblks: usize,
    fsmblks: usize,
    uordblks: usize,
    fordblks: usize,
    keepcost: usize,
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
    fn napi_get_value_int32(env: napi_env, value: napi_value, result: *mut i32) -> napi_status;
    fn napi_create_object(env: napi_env, result: *mut napi_value) -> napi_status;
    fn napi_create_int32(env: napi_env, value: i32, result: *mut napi_value) -> napi_status;
    fn napi_create_int64(env: napi_env, value: i64, result: *mut napi_value) -> napi_status;
    fn napi_create_string_utf8(
        env: napi_env,
        string: *const c_char,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_get_boolean(env: napi_env, value: bool, result: *mut napi_value) -> napi_status;
    fn napi_set_named_property(
        env: napi_env,
        object: napi_value,
        utf8name: *const c_char,
        value: napi_value,
    ) -> napi_status;
    fn napi_define_properties(
        env: napi_env,
        object: napi_value,
        property_count: usize,
        properties: *const napi_property_descriptor,
    ) -> napi_status;
    fn napi_throw_error(env: napi_env, code: *const c_char, msg: *const c_char) -> napi_status;
    fn napi_throw_type_error(
        env: napi_env,
        code: *const c_char,
        msg: *const c_char,
    ) -> napi_status;
}

extern "C" {
    fn gnu_get_libc_version() -> *const c_char;
    fn mallinfo2() -> Mallinfo2;
    fn malloc_trim(pad: usize) -> c_int;
}

unsafe fn throw(env: napi_env, message: &str) -> napi_value {
    let mut text = Vec::with_capacity(message.len() + 1);
    text.extend_from_slice(message.as_bytes());
    text.push(0);
    unsafe {
        napi_throw_error(env, ptr::null(), text.as_ptr().cast::<c_char>());
    }
    ptr::null_mut()
}

unsafe fn throw_type(env: napi_env, message: &str) -> napi_value {
    let mut text = Vec::with_capacity(message.len() + 1);
    text.extend_from_slice(message.as_bytes());
    text.push(0);
    unsafe {
        napi_throw_type_error(env, ptr::null(), text.as_ptr().cast::<c_char>());
    }
    ptr::null_mut()
}

unsafe fn set_int64(
    env: napi_env,
    object: napi_value,
    name: &'static std::ffi::CStr,
    value: usize,
) -> bool {
    let converted = i64::try_from(value).unwrap_or(i64::MAX);
    let mut js_value = ptr::null_mut();
    let status = unsafe { napi_create_int64(env, converted, &mut js_value) };
    if status != NAPI_OK {
        return false;
    }
    let set_status = unsafe { napi_set_named_property(env, object, name.as_ptr(), js_value) };
    set_status == NAPI_OK
}

unsafe fn set_bool(
    env: napi_env,
    object: napi_value,
    name: &'static std::ffi::CStr,
    value: bool,
) -> bool {
    let mut js_value = ptr::null_mut();
    let status = unsafe { napi_get_boolean(env, value, &mut js_value) };
    if status != NAPI_OK {
        return false;
    }
    let set_status = unsafe { napi_set_named_property(env, object, name.as_ptr(), js_value) };
    set_status == NAPI_OK
}

unsafe fn mallinfo_to_object(env: napi_env, info: Mallinfo2) -> napi_value {
    let mut object = ptr::null_mut();
    if unsafe { napi_create_object(env, &mut object) } != NAPI_OK {
        return unsafe { throw(env, "napi_create_object failed") };
    }
    let fields = [
        (c"arena", info.arena),
        (c"ordblks", info.ordblks),
        (c"smblks", info.smblks),
        (c"hblks", info.hblks),
        (c"hblkhd", info.hblkhd),
        (c"usmblks", info.usmblks),
        (c"fsmblks", info.fsmblks),
        (c"uordblks", info.uordblks),
        (c"fordblks", info.fordblks),
        (c"keepcost", info.keepcost),
    ];
    for (name, value) in fields {
        if !unsafe { set_int64(env, object, name, value) } {
            return unsafe { throw(env, "failed to set mallinfo2 field") };
        }
    }
    object
}

unsafe extern "C" fn napi_glibc_info(
    env: napi_env,
    _info: napi_callback_info,
) -> napi_value {
    let version_ptr = unsafe { gnu_get_libc_version() };
    let version = if version_ptr.is_null() {
        "unknown".to_owned()
    } else {
        unsafe { CStr::from_ptr(version_ptr) }
            .to_string_lossy()
            .into_owned()
    };
    let mut object = ptr::null_mut();
    if unsafe { napi_create_object(env, &mut object) } != NAPI_OK {
        return unsafe { throw(env, "napi_create_object failed") };
    }
    let mut version_value = ptr::null_mut();
    if unsafe {
        napi_create_string_utf8(
            env,
            version.as_ptr().cast::<c_char>(),
            version.len(),
            &mut version_value,
        )
    } != NAPI_OK
    {
        return unsafe { throw(env, "napi_create_string_utf8 failed") };
    }
    if unsafe {
        napi_set_named_property(env, object, c"glibc_version".as_ptr(), version_value)
    } != NAPI_OK
    {
        return unsafe { throw(env, "failed to set glibc_version") };
    }
    let bool_fields = [
        (c"glibc_available", !version_ptr.is_null() && version != "unknown"),
        (c"malloc_trim_available", true),
        (c"mallinfo2_available", true),
        (c"automatic_action", false),
    ];
    for (name, value) in bool_fields {
        if !unsafe { set_bool(env, object, name, value) } {
            return unsafe { throw(env, "failed to set glibc info bool") };
        }
    }
    let int_fields = [
        (
            c"mallinfo2_size_bytes",
            std::mem::size_of::<Mallinfo2>(),
        ),
        (c"size_t_bytes", usize::BITS as usize / 8),
        (c"napi_module_version", NODE_API_MODULE_VERSION as usize),
    ];
    for (name, value) in int_fields {
        if !unsafe { set_int64(env, object, name, value) } {
            return unsafe { throw(env, "failed to set glibc info int") };
        }
    }
    object
}

unsafe extern "C" fn napi_mallinfo2(
    env: napi_env,
    _info: napi_callback_info,
) -> napi_value {
    let snapshot = unsafe { mallinfo2() };
    unsafe { mallinfo_to_object(env, snapshot) }
}

unsafe extern "C" fn napi_malloc_trim(
    env: napi_env,
    info: napi_callback_info,
) -> napi_value {
    let mut argc = 1usize;
    let mut argv = [ptr::null_mut(); 1];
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
    if status != NAPI_OK {
        return unsafe { throw(env, "napi_get_cb_info failed") };
    }
    let pad: i32 = if argc >= 1 && !argv[0].is_null() {
        let mut kind = -1;
        if unsafe { napi_typeof(env, argv[0], &mut kind) } != NAPI_OK || kind != NAPI_NUMBER {
            return unsafe { throw_type(env, "malloc_trim pad must be a number") };
        }
        let mut value = 0i32;
        if unsafe { napi_get_value_int32(env, argv[0], &mut value) } != NAPI_OK {
            return unsafe { throw_type(env, "malloc_trim pad must be int32") };
        }
        value
    } else {
        0
    };
    if pad < 0 {
        return unsafe { throw_type(env, "malloc_trim pad must be nonnegative") };
    }
    let result = unsafe { malloc_trim(pad as usize) };
    let mut js_value = ptr::null_mut();
    if unsafe { napi_create_int32(env, result, &mut js_value) } != NAPI_OK {
        return unsafe { throw(env, "napi_create_int32 failed") };
    }
    js_value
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
pub unsafe extern "C" fn napi_register_module_v1(
    env: napi_env,
    exports: napi_value,
) -> napi_value {
    let properties = [
        napi_property_descriptor {
            utf8name: c"glibcInfo".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_glibc_info),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"mallinfo2".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_mallinfo2),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"malloc_trim".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_malloc_trim),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
    ];
    // SAFETY: exports is a valid object for the active env and descriptors
    // are static valid names/callbacks.
    let _ = unsafe {
        napi_define_properties(env, exports, properties.len(), properties.as_ptr())
    };
    exports
}
