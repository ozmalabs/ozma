//! Tiny N-API addon for the opt-in POSIX `path.basename`/`path.dirname` fast
//! path.
//!
//! The addon is intentionally dependency-free and is loaded with
//! `process.dlopen()` by `preload.cjs`. Each operation accepts exactly one
//! primitive JS string of at most 4096 UTF-16 code units, computes the Node 22
//! POSIX result over UTF-16 units in fixed bounded scratch space, and returns a
//! new V8 string. No argument or result is retained in native memory.

use std::ffi::c_char;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

type NapiEnv = *mut c_void;
type NapiValue = *mut c_void;
type NapiInfo = *mut c_void;
type NapiCallback = Option<unsafe extern "C" fn(NapiEnv, NapiInfo) -> NapiValue>;

const NAPI_OK: i32 = 0;
const NAPI_STRING: i32 = 4;
const MAX_PATH_UNITS: usize = 4096;
// One extra unit is used by N-API for its optional trailing NUL terminator.
const SCRATCH_BYTES_LIMIT: usize = (MAX_PATH_UNITS + 1) * 2;

static NATIVE_CALLS: AtomicU64 = AtomicU64::new(0);
static PEAK_SCRATCH_BYTES: AtomicUsize = AtomicUsize::new(0);

extern "C" {
    fn napi_create_double(env: NapiEnv, value: f64, result: *mut NapiValue) -> i32;
    fn napi_create_object(env: NapiEnv, result: *mut NapiValue) -> i32;
    fn napi_create_string_utf16(
        env: NapiEnv,
        value: *const u16,
        length: usize,
        result: *mut NapiValue,
    ) -> i32;
    fn napi_get_cb_info(
        env: NapiEnv,
        info: NapiInfo,
        argc: *mut usize,
        argv: *mut NapiValue,
        this_arg: *mut NapiValue,
        data: *mut *mut c_void,
    ) -> i32;
    fn napi_get_value_string_utf16(
        env: NapiEnv,
        value: NapiValue,
        buf: *mut u16,
        bufsize: usize,
        result: *mut usize,
    ) -> i32;
    fn napi_set_named_property(
        env: NapiEnv,
        object: NapiValue,
        utf8name: *const c_char,
        value: NapiValue,
    ) -> i32;
    fn napi_throw_range_error(
        env: NapiEnv,
        code: *const c_char,
        msg: *const c_char,
    ) -> i32;
    fn napi_throw_type_error(env: NapiEnv, code: *const c_char, msg: *const c_char) -> i32;
    fn napi_typeof(env: NapiEnv, value: NapiValue, result: *mut i32) -> i32;
    fn napi_create_function(
        env: NapiEnv,
        utf8name: *const c_char,
        length: usize,
        cb: NapiCallback,
        data: *mut c_void,
        result: *mut NapiValue,
    ) -> i32;
}

#[derive(Debug, PartialEq, Eq)]
enum StringResult {
    Slice(usize, usize),
    Empty,
    Root,
    DoubleRoot,
    Dot,
}

/// Pure Node 22 POSIX `basename(path)` over UTF-16 code units, without suffix.
fn basename_utf16(input: &[u16]) -> StringResult {
    let slash = u16::from(b'/');
    let mut start = 0usize;
    let mut end = None;
    let mut matched_slash = true;
    for (index, unit) in input.iter().enumerate().rev() {
        if *unit == slash {
            if !matched_slash {
                start = index + 1;
                break;
            }
        } else if end.is_none() {
            matched_slash = false;
            end = Some(index + 1);
        }
    }
    match end {
        Some(end) => StringResult::Slice(start, end),
        None => StringResult::Empty,
    }
}

/// Pure Node 22 POSIX `dirname(path)` over UTF-16 code units.
fn dirname_utf16(input: &[u16]) -> StringResult {
    if input.is_empty() {
        return StringResult::Dot;
    }
    let slash = u16::from(b'/');
    let has_root = input[0] == slash;
    let mut end = None;
    let mut matched_slash = true;
    for index in (1..input.len()).rev() {
        if input[index] == slash {
            if !matched_slash {
                end = Some(index);
                break;
            }
        } else {
            matched_slash = false;
        }
    }
    match end {
        None if has_root => StringResult::Root,
        None => StringResult::Dot,
        Some(1) if has_root => StringResult::DoubleRoot,
        Some(end) => StringResult::Slice(0, end),
    }
}

unsafe fn create_utf16(env: NapiEnv, units: &[u16]) -> NapiValue {
    let mut result: NapiValue = std::ptr::null_mut();
    if napi_create_string_utf16(env, units.as_ptr(), units.len(), &mut result) != NAPI_OK {
        return std::ptr::null_mut();
    }
    result
}

unsafe fn result_to_value(
    env: NapiEnv,
    result: StringResult,
    scratch: &[u16],
) -> NapiValue {
    match result {
        StringResult::Slice(start, end) => create_utf16(env, &scratch[start..end]),
        StringResult::Empty => create_utf16(env, &[]),
        StringResult::Root => create_utf16(env, &[u16::from(b'/')]),
        StringResult::DoubleRoot => create_utf16(env, &[u16::from(b'/'), u16::from(b'/')]),
        StringResult::Dot => create_utf16(env, &[u16::from(b'.')]),
    }
}

unsafe fn throw_type(env: NapiEnv, message: *const c_char) -> NapiValue {
    napi_throw_type_error(env, std::ptr::null(), message);
    std::ptr::null_mut()
}

unsafe fn throw_range(env: NapiEnv, message: *const c_char) -> NapiValue {
    napi_throw_range_error(env, std::ptr::null(), message);
    std::ptr::null_mut()
}

/// Shared bounded UTF-16 extraction and dispatch for one primitive string.
unsafe fn dispatch_string(
    env: NapiEnv,
    info: NapiInfo,
    operation: &'static str,
    compute: fn(&[u16]) -> StringResult,
    empty_result: StringResult,
) -> NapiValue {
    let mut argc = 2usize;
    let mut argv: [NapiValue; 2] = [std::ptr::null_mut(); 2];
    let mut this_arg: NapiValue = std::ptr::null_mut();
    let mut data: *mut c_void = std::ptr::null_mut();
    if napi_get_cb_info(
        env,
        info,
        &mut argc,
        argv.as_mut_ptr(),
        &mut this_arg,
        &mut data,
    ) != NAPI_OK
    {
        return std::ptr::null_mut();
    }
    if argc != 1 {
        return match operation {
            "basename" => throw_type(env, c"basename expects exactly one argument".as_ptr()),
            _ => throw_type(env, c"dirname expects exactly one argument".as_ptr()),
        };
    }

    let mut value_type: i32 = 0;
    if napi_typeof(env, argv[0], &mut value_type) != NAPI_OK || value_type != NAPI_STRING {
        return match operation {
            "basename" => throw_type(env, c"basename expects a primitive string".as_ptr()),
            _ => throw_type(env, c"dirname expects a primitive string".as_ptr()),
        };
    }

    let mut length = 0usize;
    if napi_get_value_string_utf16(env, argv[0], std::ptr::null_mut(), 0, &mut length) != NAPI_OK {
        return throw_type(env, c"path operation could not read string".as_ptr());
    }
    if length > MAX_PATH_UNITS {
        return throw_range(
            env,
            c"path string exceeds 4096 UTF-16 code units".as_ptr(),
        );
    }

    NATIVE_CALLS.fetch_add(1, Ordering::Relaxed);
    if length == 0 {
        return result_to_value(env, empty_result, &[]);
    }

    // Fixed stack scratch: at most 4097 UTF-16 units (8194 bytes). It is
    // overwritten on every call and never exposed or retained.
    let mut scratch = [0u16; MAX_PATH_UNITS + 1];
    let mut copied = 0usize;
    if napi_get_value_string_utf16(
        env,
        argv[0],
        scratch.as_mut_ptr(),
        length + 1,
        &mut copied,
    ) != NAPI_OK
        || copied != length
    {
        return throw_type(env, c"path operation could not copy string".as_ptr());
    }
    let scratch_bytes = (length + 1) * 2;
    debug_assert!(scratch_bytes <= SCRATCH_BYTES_LIMIT);
    PEAK_SCRATCH_BYTES.fetch_max(scratch_bytes, Ordering::Relaxed);

    let result = compute(&scratch[..length]);
    result_to_value(env, result, &scratch)
}

unsafe extern "C" fn native_basename(env: NapiEnv, info: NapiInfo) -> NapiValue {
    dispatch_string(
        env,
        info,
        "basename",
        basename_utf16,
        StringResult::Empty,
    )
}

unsafe extern "C" fn native_dirname(env: NapiEnv, info: NapiInfo) -> NapiValue {
    dispatch_string(env, info, "dirname", dirname_utf16, StringResult::Dot)
}

unsafe extern "C" fn native_get_stats(env: NapiEnv, _info: NapiInfo) -> NapiValue {
    let mut object: NapiValue = std::ptr::null_mut();
    if napi_create_object(env, &mut object) != NAPI_OK {
        return std::ptr::null_mut();
    }

    let mut calls: NapiValue = std::ptr::null_mut();
    let calls_value = NATIVE_CALLS.load(Ordering::Relaxed) as f64;
    if napi_create_double(env, calls_value, &mut calls) != NAPI_OK {
        return std::ptr::null_mut();
    }
    if napi_set_named_property(env, object, c"native_calls".as_ptr(), calls) != NAPI_OK {
        return std::ptr::null_mut();
    }

    let mut peak: NapiValue = std::ptr::null_mut();
    let peak_value = PEAK_SCRATCH_BYTES.load(Ordering::Relaxed) as f64;
    if napi_create_double(env, peak_value, &mut peak) != NAPI_OK {
        return std::ptr::null_mut();
    }
    if napi_set_named_property(env, object, c"peak_scratch_bytes".as_ptr(), peak) != NAPI_OK {
        return std::ptr::null_mut();
    }

    object
}

#[no_mangle]
pub extern "C" fn node_api_module_get_api_version_v1() -> i32 {
    8
}

/// N-API module entry point used by `process.dlopen()`.
///
/// # Safety
/// Node supplies valid N-API handles for the current environment.
#[no_mangle]
pub unsafe extern "C" fn napi_register_module_v1(env: NapiEnv, exports: NapiValue) -> NapiValue {
    let mut basename_fn: NapiValue = std::ptr::null_mut();
    if napi_create_function(
        env,
        c"basename".as_ptr(),
        8,
        Some(native_basename),
        std::ptr::null_mut(),
        &mut basename_fn,
    ) != NAPI_OK
    {
        return exports;
    }
    if napi_set_named_property(env, exports, c"basename".as_ptr(), basename_fn) != NAPI_OK {
        return exports;
    }

    let mut dirname_fn: NapiValue = std::ptr::null_mut();
    if napi_create_function(
        env,
        c"dirname".as_ptr(),
        7,
        Some(native_dirname),
        std::ptr::null_mut(),
        &mut dirname_fn,
    ) != NAPI_OK
    {
        return exports;
    }
    if napi_set_named_property(env, exports, c"dirname".as_ptr(), dirname_fn) != NAPI_OK {
        return exports;
    }

    let mut stats_fn: NapiValue = std::ptr::null_mut();
    if napi_create_function(
        env,
        c"getStats".as_ptr(),
        8,
        Some(native_get_stats),
        std::ptr::null_mut(),
        &mut stats_fn,
    ) != NAPI_OK
    {
        return exports;
    }
    let _ = napi_set_named_property(env, exports, c"getStats".as_ptr(), stats_fn);
    exports
}

#[cfg(test)]
mod tests {
    use super::{basename_utf16, dirname_utf16, StringResult};

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn apply(result: StringResult, input: &[u16]) -> Vec<u16> {
        match result {
            StringResult::Slice(start, end) => input[start..end].to_vec(),
            StringResult::Empty => Vec::new(),
            StringResult::Root => units("/"),
            StringResult::DoubleRoot => units("//"),
            StringResult::Dot => units("."),
        }
    }

    fn basename(text: &str) -> String {
        let input = units(text);
        String::from_utf16_lossy(&apply(basename_utf16(&input), &input))
    }

    fn dirname(text: &str) -> String {
        let input = units(text);
        String::from_utf16_lossy(&apply(dirname_utf16(&input), &input))
    }

    #[test]
    fn posix_basename_matches_node_22() {
        let cases = [
            ("", ""),
            ("/", ""),
            ("//", ""),
            ("///", ""),
            ("a", "a"),
            ("/a", "a"),
            ("a/", "a"),
            ("/a/", "a"),
            ("a/b", "b"),
            ("a//b", "b"),
            ("a//b//", "b"),
            ("//a", "a"),
            ("///a", "a"),
            ("a\\b", "a\\b"),
            ("." , "."),
            ("..", ".."),
            ("/a/..", ".."),
        ];
        for (input, expected) in cases {
            assert_eq!(basename(input), expected, "basename({input:?})");
        }
    }

    #[test]
    fn posix_dirname_matches_node_22_including_double_slash_roots() {
        let cases = [
            ("", "."),
            ("/", "/"),
            ("//", "/"),
            ("///", "/"),
            ("a", "."),
            ("/a", "/"),
            ("a/", "."),
            ("a/b", "a"),
            ("//a", "//"),
            ("//a/b", "//a"),
            ("///a", "//"),
            ("a//b", "a/"),
            ("a//b//", "a/"),
            ("..", "."),
            ("../a", ".."),
            (".", "."),
            ("./a", "."),
            ("a/..", "a"),
            ("\\", "."),
            ("a\\b", "."),
            ("/a//b//", "/a/"),
            ("/a/./", "/a"),
        ];
        for (input, expected) in cases {
            assert_eq!(dirname(input), expected, "dirname({input:?})");
        }
    }

    #[test]
    fn lone_surrogates_and_unicode_are_preserved_by_code_unit() {
        let input: Vec<u16> = vec![0x2f, b'a' as u16, 0x2f, 0xd800, 0x0062, 0xdc00, 0x2f];
        assert_eq!(basename_utf16(&input), StringResult::Slice(3, 6));
        assert_eq!(dirname_utf16(&input), StringResult::Slice(0, 2));
        let input2: Vec<u16> = vec![0x2f, 0xd800, 0x0062, 0xdc00];
        assert_eq!(basename_utf16(&input2), StringResult::Slice(1, 4));
        assert_eq!(dirname_utf16(&input2), StringResult::Root);
    }

    #[test]
    fn max_length_is_handled_without_suffix_rules() {
        let input: Vec<u16> = std::iter::repeat_n(b'x' as u16, 4096).collect();
        assert_eq!(basename_utf16(&input), StringResult::Slice(0, 4096));
        let slash_input: Vec<u16> = std::iter::repeat_n(b'/' as u16, 4096).collect();
        assert_eq!(basename_utf16(&slash_input), StringResult::Empty);
        assert_eq!(dirname_utf16(&slash_input), StringResult::Root);
    }
}
