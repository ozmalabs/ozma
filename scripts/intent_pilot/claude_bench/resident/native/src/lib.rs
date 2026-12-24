//! Owned Node-API host for the published `truncateStart` diff layout helper.
//!
//! The addon has no build-time dependencies or generated N-API bindings. It
//! declares only the small N-API ABI surface it uses. The supported native
//! contract is valid UTF-8 / Unicode scalar text and a nonnegative uint32
//! cell budget, matching the standalone Rust candidate's domain. Unpaired
//! UTF-16 surrogates and invalid UTF-8 bytes are rejected instead of being
//! silently replaced.

#![allow(non_camel_case_types)]

use std::borrow::Cow;
use std::ffi::{c_char, c_void};
use std::ptr;

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_callback = Option<unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value>;

const NAPI_OK: napi_status = 0;
const NAPI_NUMBER: i32 = 3;
const NAPI_OBJECT: i32 = 6;
const NAPI_STRING: i32 = 4;
const NAPI_UINT8_ARRAY: i32 = 1;
const NAPI_UINT32_ARRAY: i32 = 6;
const NAPI_INT32_ARRAY: i32 = 5;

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
    fn napi_create_int32(env: napi_env, value: i32, result: *mut napi_value) -> napi_status;
    fn napi_get_typedarray_info(
        env: napi_env,
        typedarray: napi_value,
        type_: *mut i32,
        length: *mut usize,
        data: *mut *mut c_void,
        arraybuffer: *mut napi_value,
        byte_offset: *mut usize,
    ) -> napi_status;
    fn napi_define_properties(
        env: napi_env,
        object: napi_value,
        property_count: usize,
        properties: *const napi_property_descriptor,
    ) -> napi_status;
    fn napi_throw_error(env: napi_env, code: *const c_char, msg: *const c_char) -> napi_status;
}

const FIRST_WIDE_POINT: u32 = 0x0300;
const WIDE_RANGES: &[(u32, u32)] = &[
    (0x1100, 0x115f),
    (0x2e80, 0x303e),
    (0x3041, 0x33ff),
    (0x3400, 0x4dbf),
    (0x4e00, 0x9fff),
    (0xa000, 0xa4cf),
    (0xac00, 0xd7a3),
    (0xf900, 0xfaff),
    (0xfe30, 0xfe4f),
    (0xff00, 0xff60),
    (0xffe0, 0xffe6),
    (0x1f300, 0x1f64f),
    (0x1f900, 0x1f9ff),
    (0x20000, 0x3fffd),
];
const ZERO_WIDTH_RANGES: &[(u32, u32)] = &[
    (0x0300, 0x036f),
    (0x200b, 0x200f),
    (0xfe00, 0xfe0f),
    (0x20d0, 0x20ff),
];

#[inline]
fn cell_width_point(point: u32) -> usize {
    if point < FIRST_WIDE_POINT {
        return 1;
    }
    if ZERO_WIDTH_RANGES
        .iter()
        .any(|&(low, high)| point >= low && point <= high)
    {
        return 0;
    }
    if WIDE_RANGES
        .iter()
        .any(|&(low, high)| point >= low && point <= high)
    {
        return 2;
    }
    1
}

#[inline]
fn charged_width_point(point: u32) -> usize {
    cell_width_point(point).max(1)
}

#[inline]
fn charged_width(text: &str) -> usize {
    text.chars().map(|ch| charged_width_point(ch as u32)).sum()
}

fn truncate_start_str<'a>(text: &'a str, cells: u32) -> Cow<'a, str> {
    let budget = cells as usize;
    if charged_width(text) <= budget {
        return Cow::Borrowed(text);
    }
    let mut suffix_start = text.len();
    let mut kept_width = 0usize;
    for (index, ch) in text.char_indices().rev() {
        let width = charged_width_point(ch as u32);
        if kept_width + width + 1 > budget {
            break;
        }
        kept_width += width;
        suffix_start = index;
    }
    let tail = &text[suffix_start..];
    let mut output = String::with_capacity('…'.len_utf8() + tail.len());
    output.push('…');
    output.push_str(tail);
    Cow::Owned(output)
}

unsafe fn int32(env: napi_env, number: i32) -> napi_value {
    let mut value: napi_value = ptr::null_mut();
    if napi_create_int32(env, number, &mut value) != NAPI_OK {
        return ptr::null_mut();
    }
    value
}

unsafe fn fail(env: napi_env, message: &'static str) -> napi_value {
    let text = format!("{message}\0");
    napi_throw_error(env, ptr::null(), text.as_ptr() as *const c_char);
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

unsafe fn number_arg(env: napi_env, value: napi_value) -> Result<f64, ()> {
    let mut kind: i32 = -1;
    if napi_typeof(env, value, &mut kind) != NAPI_OK || kind != NAPI_NUMBER {
        return Err(());
    }
    let mut number = 0.0f64;
    if napi_get_value_double(env, value, &mut number) != NAPI_OK {
        return Err(());
    }
    Ok(number)
}

fn cells_from_number(number: f64) -> Option<u32> {
    if number.is_finite() && number >= 0.0 && number <= u32::MAX as f64 && number.fract() == 0.0 {
        Some(number as u32)
    } else {
        None
    }
}

extern "C" {
    fn napi_is_arraybuffer(env: napi_env, value: napi_value, result: *mut bool) -> i32;
}

fn disjoint(ranges: &[(*mut u8, usize)]) -> bool {
    ranges.iter().enumerate().all(|(i, &(a, n))| {
        n == 0
            || ranges[..i].iter().all(|&(b, m)| {
                m == 0
                    || (a as usize).saturating_add(n) <= b as usize
                    || (b as usize).saturating_add(m) <= a as usize
            })
    })
}

unsafe fn typed_arg(
    env: napi_env,
    value: napi_value,
    expected: i32,
) -> Result<(*mut u8, usize), ()> {
    let mut kind = -1;
    if napi_typeof(env, value, &mut kind) != NAPI_OK || kind != NAPI_OBJECT {
        // The typed-array check below confirms the exact array shape.
        return Err(());
    }
    let mut array_type = -1;
    let mut length = 0usize;
    let mut data: *mut c_void = ptr::null_mut();
    let mut arraybuffer: napi_value = ptr::null_mut();
    let mut byte_offset = 0usize;
    if napi_get_typedarray_info(
        env,
        value,
        &mut array_type,
        &mut length,
        &mut data,
        &mut arraybuffer,
        &mut byte_offset,
    ) != NAPI_OK
    {
        return Err(());
    }
    let mut ordinary = false;
    let stride = if expected == NAPI_UINT8_ARRAY { 1 } else { 4 };
    if array_type != expected
        || napi_is_arraybuffer(env, arraybuffer, &mut ordinary) != NAPI_OK
        || !ordinary
        || length > isize::MAX as usize / stride
        || (length != 0 && (data.is_null() || !(data as usize).is_multiple_of(stride)))
    {
        return Err(());
    }
    Ok((data as *mut u8, length))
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

unsafe extern "C" fn napi_truncate_string(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 2];
    if args(env, info, &mut argv) < 2 {
        return fail(env, "truncate(text, cells) expects two arguments");
    }
    let text = match string_arg(env, argv[0]) {
        Ok(text) => text,
        Err(message) => return fail(env, message),
    };
    let cells = match number_arg(env, argv[1]).ok().and_then(cells_from_number) {
        Some(cells) => cells,
        None => return fail(env, "cells must be a nonnegative integer within uint32"),
    };
    let result = truncate_start_str(&text, cells);
    let bytes = result.as_bytes();
    let mut value: napi_value = ptr::null_mut();
    if napi_create_string_utf8(
        env,
        bytes.as_ptr() as *const c_char,
        bytes.len(),
        &mut value,
    ) != NAPI_OK
    {
        return fail(env, "could not create result string");
    }
    value
}

/// Borrow `input` and `output` typed buffers. Return:
/// - `>= 0`: bytes written to `output` (owned result);
/// - `-1`: invalid UTF-8, unsupported size or output capacity too small;
/// - `<= -2`: input bytes are the result; length is `-return - 2` (borrowed).
unsafe extern "C" fn napi_truncate_borrowed(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 3];
    if args(env, info, &mut argv) < 3 {
        return fail(
            env,
            "truncateBorrowed(input, cells, output) expects three arguments",
        );
    }
    let (input_data, input_len) = match typed_arg(env, argv[0], NAPI_UINT8_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "input must be a Uint8Array"),
    };
    let cells = match number_arg(env, argv[1]).ok().and_then(cells_from_number) {
        Some(cells) => cells,
        None => return fail(env, "cells must be a nonnegative integer within uint32"),
    };
    let (output_data, output_len) = match typed_arg(env, argv[2], NAPI_UINT8_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "output must be a Uint8Array"),
    };
    if input_len > i32::MAX as usize - 2
        || output_len > i32::MAX as usize
        || !disjoint(&[(input_data, input_len), (output_data, output_len)])
    {
        return int32(env, -1);
    }
    let input = if input_len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(input_data, input_len)
    };
    let text = match std::str::from_utf8(input) {
        Ok(text) => text,
        Err(_) => return int32(env, -1),
    };
    match truncate_start_str(text, cells) {
        Cow::Borrowed(_) => int32(env, -(input_len as i32) - 2),
        Cow::Owned(output) => {
            if output.len() > output_len {
                return int32(env, -1);
            }
            if !output.is_empty() {
                ptr::copy_nonoverlapping(output.as_ptr(), output_data, output.len());
            }
            int32(env, output.len() as i32)
        }
    }
}

/// Evaluate shared representation buffers without per-item string copies.
/// Each result records either an owned byte range in `output` (length >= 0) or
/// a borrowed byte range in `data` (length <= -2, length = -value - 2).
/// Returns total bytes written to `output`, or `-1` on invalid input/capacity.
unsafe extern "C" fn napi_truncate_shared(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argv = [ptr::null_mut(); 7];
    if args(env, info, &mut argv) < 7 {
        return fail(env, "truncateShared expects seven typed-buffer arguments");
    }
    let (data_ptr, data_len) = match typed_arg(env, argv[0], NAPI_UINT8_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "data must be a Uint8Array"),
    };
    let (offsets_ptr, offsets_len) = match typed_arg(env, argv[1], NAPI_UINT32_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "offsets must be a Uint32Array"),
    };
    let (cells_ptr, cells_len) = match typed_arg(env, argv[2], NAPI_UINT32_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "cells must be a Uint32Array"),
    };
    let (output_ptr, output_len) = match typed_arg(env, argv[3], NAPI_UINT8_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "output must be a Uint8Array"),
    };
    let (out_offsets_ptr, out_offsets_len) = match typed_arg(env, argv[4], NAPI_UINT32_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "outOffsets must be a Uint32Array"),
    };
    let (out_lengths_ptr, out_lengths_len) = match typed_arg(env, argv[5], NAPI_INT32_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "outLengths must be an Int32Array"),
    };
    let (data_lengths_ptr, data_lengths_len) = match typed_arg(env, argv[6], NAPI_UINT32_ARRAY) {
        Ok(parts) => parts,
        Err(()) => return fail(env, "dataLengths must be a Uint32Array"),
    };
    let count = offsets_len;
    if cells_len != count
        || out_offsets_len != count
        || out_lengths_len != count
        || data_lengths_len != count
    {
        return fail(env, "shared array lengths must match");
    }
    if output_len > i32::MAX as usize
        || !disjoint(&[
            (data_ptr, data_len),
            (offsets_ptr, count * 4),
            (cells_ptr, count * 4),
            (output_ptr, output_len),
            (out_offsets_ptr, count * 4),
            (out_lengths_ptr, count * 4),
            (data_lengths_ptr, count * 4),
        ])
    {
        return int32(env, -1);
    }
    let data = if data_len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data_ptr, data_len)
    };
    let offsets = if count == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(offsets_ptr as *const u32, count)
    };
    let cells = if count == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(cells_ptr as *const u32, count)
    };
    let data_lengths = if count == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data_lengths_ptr as *const u32, count)
    };
    let out_offsets = if count == 0 {
        &mut [][..]
    } else {
        std::slice::from_raw_parts_mut(out_offsets_ptr as *mut u32, count)
    };
    let out_lengths = if count == 0 {
        &mut [][..]
    } else {
        std::slice::from_raw_parts_mut(out_lengths_ptr as *mut i32, count)
    };
    let mut cursor = 0usize;
    for index in 0..count {
        let offset = offsets[index] as usize;
        let item_len = data_lengths[index] as usize;
        let end = match offset.checked_add(item_len) {
            Some(end) if end <= data.len() => end,
            _ => return int32(env, -1),
        };
        let text = match std::str::from_utf8(&data[offset..end]) {
            Ok(text) => text,
            Err(_) => return int32(env, -1),
        };
        match truncate_start_str(text, cells[index]) {
            Cow::Borrowed(_) => {
                if item_len > i32::MAX as usize - 2 {
                    return int32(env, -1);
                }
                out_offsets[index] = offset as u32;
                out_lengths[index] = -(item_len as i32) - 2;
            }
            Cow::Owned(output) => {
                if output.len() > i32::MAX as usize || cursor + output.len() > output_len {
                    return int32(env, -1);
                }
                if !output.is_empty() {
                    ptr::copy_nonoverlapping(output.as_ptr(), output_ptr.add(cursor), output.len());
                }
                if cursor > u32::MAX as usize {
                    return int32(env, -1);
                }
                out_offsets[index] = cursor as u32;
                out_lengths[index] = output.len() as i32;
                cursor += output.len();
            }
        }
    }
    int32(env, cursor as i32)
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
            utf8name: c"truncate".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_truncate_string),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"truncateBorrowed".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_truncate_borrowed),
            getter: None,
            setter: None,
            value: ptr::null_mut(),
            attributes: 0,
            data: ptr::null_mut(),
        },
        napi_property_descriptor {
            utf8name: c"truncateShared".as_ptr(),
            name: ptr::null_mut(),
            method: Some(napi_truncate_shared),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn examples_match_published_layout_helper() {
        assert_eq!(truncate_start_str("src/a.ts", 20).as_ref(), "src/a.ts");
        assert!(matches!(
            truncate_start_str("src/a.ts", 20),
            Cow::Borrowed(_)
        ));
        assert_eq!(
            truncate_start_str("very/long/leading/dirs/file.ts", 12).as_ref(),
            "…irs/file.ts"
        );
        let padded = format!("src/{}x.ts", "\u{0301}".repeat(2000));
        let cut = truncate_start_str(&padded, 20);
        assert!(matches!(cut, Cow::Owned(_)));
        assert_eq!(cut.chars().count(), 20);
    }

    #[test]
    fn zero_budget_keeps_only_ellipsis() {
        let cut = truncate_start_str("a", 0);
        assert_eq!(cut.as_ref(), "…");
        assert_eq!(truncate_start_str("", 0).as_ref(), "");
    }
}
