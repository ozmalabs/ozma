// SPDX-License-Identifier: AGPL-3.0-only
//! JNI entrypoints for `labs.ozma.android.ffi.OzmaNative`.
//!
//! Each exported function accepts a `JString` payload, delegates to the shared
//! JSON envelope helpers in the crate root, catches any unexpected Rust panic
//! before crossing the FFI boundary, and returns a Java `String` containing
//! `{"ok":true,"data":...}` or `{"ok":false,"error":"..."}`.

use std::sync::Arc;

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jbyte, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use serde::Serialize;

use crate::session::{global_registry, AndroidSessionConfig, SessionObserver, SessionSnapshot};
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

struct JniSessionObserver {
    vm: JavaVM,
    callback: GlobalRef,
}

impl JniSessionObserver {
    fn clear_exception(env: &mut JNIEnv<'_>) {
        if let Ok(true) = env.exception_check() {
            let _ = env.exception_clear();
        }
    }
}

impl SessionObserver for JniSessionObserver {
    fn on_video_access_unit(&self, data: &[u8], sequence: u64, keyframe: bool) {
        let Ok(mut env) = self.vm.attach_current_thread() else {
            return;
        };
        let _ = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let arr = env.byte_array_from_slice(data)?;
            let kf: jbyte = if keyframe { 1 } else { 0 };
            let res = env.call_method(
                &self.callback,
                "onVideoAccessUnit",
                "([BJB)V",
                &[
                    JValue::Object(&arr),
                    JValue::Long(sequence as jlong),
                    JValue::Byte(kf),
                ],
            );
            if res.is_err() {
                Self::clear_exception(env);
            }
            Ok(())
        });
    }

    fn on_audio_pcm(&self, data: &[u8]) {
        let Ok(mut env) = self.vm.attach_current_thread() else {
            return;
        };
        let _ = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let arr = env.byte_array_from_slice(data)?;
            let res = env.call_method(
                &self.callback,
                "onAudioPcm",
                "([B)V",
                &[JValue::Object(&arr)],
            );
            if res.is_err() {
                Self::clear_exception(env);
            }
            Ok(())
        });
    }

    fn on_state_changed(&self, state: &str) {
        let Ok(mut env) = self.vm.attach_current_thread() else {
            return;
        };
        let _ = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let jstate = env.new_string(state)?;
            let res = env.call_method(
                &self.callback,
                "onStateChanged",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jstate)],
            );
            if res.is_err() {
                Self::clear_exception(env);
            }
            Ok(())
        });
    }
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

/// JNI bridge for `labs.ozma.android.ffi.OzmaNative.connectSession(String, Object)`.
///
/// Returns a non-zero session handle on success, or `0` on invalid input/error.
#[no_mangle]
pub extern "system" fn Java_labs_ozma_android_ffi_OzmaNative_connectSession<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    config_json: JString<'local>,
    callback: JObject<'local>,
) -> jlong {
    if config_json.is_null() || callback.is_null() {
        return 0;
    }

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let raw = read_jstring(&mut env, &config_json).ok()?;
        let config: AndroidSessionConfig = serde_json::from_str(&raw).ok()?;
        let vm = env.get_java_vm().ok()?;
        let callback_ref = env.new_global_ref(callback).ok()?;
        let observer = Arc::new(JniSessionObserver {
            vm,
            callback: callback_ref,
        });
        let handle = global_registry().connect_session(config, observer).ok()?;
        jlong::try_from(handle).ok()
    }));

    match result {
        Ok(Some(handle)) => handle,
        _ => 0,
    }
}

/// JNI bridge for `labs.ozma.android.ffi.OzmaNative.sendInputEvents(long, String)`.
#[no_mangle]
pub extern "system" fn Java_labs_ozma_android_ffi_OzmaNative_sendInputEvents<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    events_json: JString<'local>,
) -> jstring {
    if handle <= 0 {
        let json = into_json_envelope::<usize>(Err("invalid session handle".to_string()));
        return to_jstring(&mut env, &json);
    }
    let handle_u64 = handle as u64;
    dispatch_jni(&mut env, &events_json, |raw| {
        global_registry().send_input_events_json(handle_u64, raw)
    })
}

/// JNI bridge for `labs.ozma.android.ffi.OzmaNative.disconnectSession(long)`.
#[no_mangle]
pub extern "system" fn Java_labs_ozma_android_ffi_OzmaNative_disconnectSession<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> jboolean {
    if handle <= 0 {
        return JNI_FALSE;
    }
    let handle_u64 = handle as u64;
    match std::panic::catch_unwind(|| global_registry().disconnect_session(handle_u64)) {
        Ok(true) => JNI_TRUE,
        _ => JNI_FALSE,
    }
}

/// JNI bridge for `labs.ozma.android.ffi.OzmaNative.getSessionSnapshot(long)`.
#[no_mangle]
pub extern "system" fn Java_labs_ozma_android_ffi_OzmaNative_getSessionSnapshot<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> jstring {
    let res = if handle <= 0 {
        Err("invalid session handle".to_string())
    } else {
        let handle_u64 = handle as u64;
        match std::panic::catch_unwind(|| global_registry().get_session_snapshot(handle_u64)) {
            Ok(inner) => inner,
            Err(_) => Err("unexpected panic in JNI".to_string()),
        }
    };
    let json = into_json_envelope::<SessionSnapshot>(res);
    to_jstring(&mut env, &json)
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
