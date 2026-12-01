// SPDX-License-Identifier: AGPL-3.0-only
//! JNI entrypoints for `labs.ozma.android.ffi.OzmaNative`.
//!
//! Each exported function accepts a `JString` payload, delegates to the shared
//! JSON envelope helpers in the crate root, catches any unexpected Rust panic
//! before crossing the FFI boundary, and returns a Java `String` containing
//! `{"ok":true,"data":...}` or `{"ok":false,"error":"..."}`.

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;
use serde::Serialize;

use crate::{
    into_json_envelope, parse_enrollment_uri_str, project_display_ir_str, translate_touch_str,
};

fn read_jstring(env: &mut JNIEnv<'_>, input: &JString<'_>) -> Result<String, String> {
    if input.is_null() {
        return Err("null string passed to JNI function".to_string());
    }
    let java_str = env
        .get_string(input)
        .map_err(|err| format!("failed to read JNI string: {err}"))?;
    Ok(java_str.into())
}

fn to_jstring(env: &mut JNIEnv<'_>, text: &str) -> jstring {
    match env.new_string(text) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

fn dispatch_jni<F, T>(env: &mut JNIEnv<'_>, input: &JString<'_>, op: F) -> jstring
where
    F: FnOnce(&str) -> Result<T, String>,
    T: Serialize,
{
    let json = match read_jstring(env, input) {
        Ok(raw) => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| op(&raw))) {
            Ok(res) => into_json_envelope(res),
            Err(_) => r#"{"ok":false,"error":"unexpected panic in JNI"}"#.to_string(),
        },
        Err(err) => into_json_envelope::<()>(Err(err)),
    };

    to_jstring(env, &json)
}

/// JNI bridge for `labs.ozma.android.ffi.OzmaNative.parseEnrollmentUri(String)`.
#[no_mangle]
pub extern "system" fn Java_labs_ozma_android_ffi_OzmaNative_parseEnrollmentUri<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    uri: JString<'local>,
) -> jstring {
    dispatch_jni(&mut env, &uri, parse_enrollment_uri_str)
}

/// JNI bridge for `labs.ozma.android.ffi.OzmaNative.translateTouch(String)`.
#[no_mangle]
pub extern "system" fn Java_labs_ozma_android_ffi_OzmaNative_translateTouch<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    request_json: JString<'local>,
) -> jstring {
    dispatch_jni(&mut env, &request_json, translate_touch_str)
}

/// JNI bridge for `labs.ozma.android.ffi.OzmaNative.projectDisplayIr(String)`.
#[no_mangle]
pub extern "system" fn Java_labs_ozma_android_ffi_OzmaNative_projectDisplayIr<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    ir_json: JString<'local>,
) -> jstring {
    dispatch_jni(&mut env, &ir_json, project_display_ir_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jni_helpers_produce_valid_envelopes() {
        let fp = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let uri = format!("ozma-enroll://v1/tok_1234567890/{fp}/ctrl.ozma.local:8443");
        let ok_json = into_json_envelope(parse_enrollment_uri_str(&uri));
        let ok_val: serde_json::Value = serde_json::from_str(&ok_json).unwrap();
        assert_eq!(ok_val["ok"], true);
        assert_eq!(ok_val["data"]["host"], "ctrl.ozma.local");

        let err_json = into_json_envelope(parse_enrollment_uri_str("invalid://uri"));
        let err_val: serde_json::Value = serde_json::from_str(&err_json).unwrap();
        assert_eq!(err_val["ok"], false);
        assert!(err_val["error"].as_str().is_some());
    }
}
