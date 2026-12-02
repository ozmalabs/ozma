// SPDX-License-Identifier: AGPL-3.0-only
//! C-ABI and Rust FFI bridge for the Ozma Android client.
//!
//! All C-ABI functions accept UTF-8 `*const c_char` inputs, return heap-allocated
//! JSON `*mut c_char` envelopes (`{"ok":true,"data":...}` or
//! `{"ok":false,"error":"..."}`), and must be freed with
//! [`ozma_ffi_free_string`]. Null input pointers are rejected safely without
//! dereferencing.

pub mod display_ir;
pub mod enrollment;
pub mod input;
#[cfg(feature = "jni")]
pub mod jni_bridge;
pub mod session;

use std::ffi::{CStr, CString};
use std::os::raw::c_char;

use ozma_protocol::ids::DisplayId;
use serde::{Deserialize, Serialize};

use crate::display_ir::project_display_ir;
use crate::enrollment::EnrollmentUri;
use crate::input::{translate_touch_with_config, MobileTouchEvent, PointerMode};
use crate::session::{global_registry, SessionSnapshot};

/// JSON envelope returned by all C-ABI FFI functions.
#[derive(Debug, Serialize, Deserialize)]
struct FfiResponse<T> {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// JSON request payload for [`ozma_ffi_translate_touch`].
#[derive(Debug, Deserialize)]
pub struct TranslateTouchRequest {
    #[serde(default)]
    pub mode: PointerMode,
    pub target_width: u32,
    pub target_height: u32,
    #[serde(default = "default_sensitivity")]
    pub trackpad_sensitivity: f32,
    #[serde(default)]
    pub display_id: Option<String>,
    pub event: MobileTouchEvent,
}

const fn default_sensitivity() -> f32 {
    1.0
}

/// Maximum UTF-8 payload accepted by a C-ABI string input.
pub const MAX_FFI_INPUT_BYTES: usize = 8 * 1024 * 1024;

unsafe fn read_c_str(ptr: *const c_char) -> Result<String, String> {
    if ptr.is_null() {
        return Err("null pointer passed to FFI function".to_string());
    }
    let cstr = unsafe { CStr::from_ptr(ptr) };
    if cstr.to_bytes().len() > MAX_FFI_INPUT_BYTES {
        return Err(format!(
            "FFI input exceeds the {} byte limit",
            MAX_FFI_INPUT_BYTES
        ));
    }
    cstr.to_str()
        .map(str::to_string)
        .map_err(|err| format!("invalid UTF-8 input: {err}"))
}

pub(crate) fn into_json_envelope<T: Serialize>(result: Result<T, String>) -> String {
    let envelope = match result {
        Ok(data) => FfiResponse {
            ok: true,
            data: Some(data),
            error: None,
        },
        Err(err) => FfiResponse {
            ok: false,
            data: None,
            error: Some(err),
        },
    };

    serde_json::to_string(&envelope)
        .unwrap_or_else(|err| format!(r#"{{"ok":false,"error":"serialization failed: {err}"}}"#))
}

fn into_raw_json<T: Serialize>(result: Result<T, String>) -> *mut c_char {
    let json = into_json_envelope(result);
    let sanitized = json.replace('\0', "");
    CString::new(sanitized)
        .expect("NUL bytes were stripped before CString::new")
        .into_raw()
}

pub(crate) fn parse_enrollment_uri_str(raw: &str) -> Result<EnrollmentUri, String> {
    EnrollmentUri::parse(raw).map_err(|err| err.to_string())
}

pub(crate) fn translate_touch_str(
    raw: &str,
) -> Result<Vec<ozma_protocol::input::InputEvent>, String> {
    let req: TranslateTouchRequest =
        serde_json::from_str(raw).map_err(|err| format!("invalid touch request JSON: {err}"))?;
    Ok(translate_touch_with_config(
        req.mode,
        req.target_width,
        req.target_height,
        req.trackpad_sensitivity,
        req.display_id.map(DisplayId::new),
        &req.event,
    ))
}

pub(crate) fn project_display_ir_str(
    raw: &str,
) -> Result<display_ir::AndroidDisplayProjection, String> {
    project_display_ir(raw).map_err(|err| err.to_string())
}

/// Parses and validates an `ozma-enroll://v1/...` URI.
///
/// # Safety
///
/// `uri` must either be null or point to a valid NUL-terminated UTF-8 C string.
/// The returned pointer must be freed with [`ozma_ffi_free_string`].
#[no_mangle]
pub unsafe extern "C" fn ozma_ffi_parse_enrollment_uri(uri: *const c_char) -> *mut c_char {
    let res = std::panic::catch_unwind(|| {
        let raw = unsafe { read_c_str(uri) }?;
        parse_enrollment_uri_str(&raw)
    });

    match res {
        Ok(inner) => into_raw_json(inner),
        Err(_) => into_raw_json::<EnrollmentUri>(Err("unexpected panic in FFI".to_string())),
    }
}

/// Translates a JSON [`TranslateTouchRequest`] into canonical `InputEvent`s.
///
/// # Safety
///
/// `request_json` must either be null or point to a valid NUL-terminated UTF-8
/// C string. The returned pointer must be freed with [`ozma_ffi_free_string`].
#[no_mangle]
pub unsafe extern "C" fn ozma_ffi_translate_touch(request_json: *const c_char) -> *mut c_char {
    let res = std::panic::catch_unwind(|| {
        let raw = unsafe { read_c_str(request_json) }?;
        translate_touch_str(&raw)
    });

    match res {
        Ok(inner) => into_raw_json(inner),
        Err(_) => into_raw_json::<Vec<ozma_protocol::input::InputEvent>>(Err(
            "unexpected panic in FFI".to_string(),
        )),
    }
}

/// Projects a serialized `ozma-display-ir` `PhysicalScene` JSON string into a
/// flat [`display_ir::AndroidDisplayProjection`].
///
/// # Safety
///
/// `scene_json` must either be null or point to a valid NUL-terminated UTF-8 C
/// string. The returned pointer must be freed with [`ozma_ffi_free_string`].
#[no_mangle]
pub unsafe extern "C" fn ozma_ffi_project_display_ir(scene_json: *const c_char) -> *mut c_char {
    let res = std::panic::catch_unwind(|| {
        let raw = unsafe { read_c_str(scene_json) }?;
        project_display_ir_str(&raw)
    });

    match res {
        Ok(inner) => into_raw_json(inner),
        Err(_) => into_raw_json::<display_ir::AndroidDisplayProjection>(Err(
            "unexpected panic in FFI".to_string(),
        )),
    }
}

/// Returns the current [`SessionSnapshot`] for an active session handle.
///
/// # Safety
///
/// The returned pointer must be freed with [`ozma_ffi_free_string`].
#[no_mangle]
pub unsafe extern "C" fn ozma_ffi_session_snapshot(handle: u64) -> *mut c_char {
    let res = std::panic::catch_unwind(|| global_registry().get_session_snapshot(handle));

    match res {
        Ok(inner) => into_raw_json(inner),
        Err(_) => into_raw_json::<SessionSnapshot>(Err("unexpected panic in FFI".to_string())),
    }
}

/// Disconnects and removes an active session handle.
///
/// # Safety
///
/// The returned pointer must be freed with [`ozma_ffi_free_string`].
#[no_mangle]
pub unsafe extern "C" fn ozma_ffi_disconnect_session(handle: u64) -> *mut c_char {
    let res = std::panic::catch_unwind(|| Ok(global_registry().disconnect_session(handle)));

    match res {
        Ok(inner) => into_raw_json(inner),
        Err(_) => into_raw_json::<bool>(Err("unexpected panic in FFI".to_string())),
    }
}

/// Dispatches a JSON array of canonical `InputEvent`s on an active session.
///
/// # Safety
///
/// `events_json` must either be null or point to a valid NUL-terminated UTF-8
/// C string. The returned pointer must be freed with [`ozma_ffi_free_string`].
#[no_mangle]
pub unsafe extern "C" fn ozma_ffi_send_input_events(
    handle: u64,
    events_json: *const c_char,
) -> *mut c_char {
    let res = std::panic::catch_unwind(|| {
        let raw = unsafe { read_c_str(events_json) }?;
        global_registry().send_input_events_json(handle, &raw)
    });

    match res {
        Ok(inner) => into_raw_json(inner),
        Err(_) => into_raw_json::<usize>(Err("unexpected panic in FFI".to_string())),
    }
}

/// Frees a string previously returned by an `ozma_ffi_*` function.
///
/// Passing a null pointer is a safe no-op.
///
/// # Safety
///
/// `ptr` must be null or a pointer previously returned by an `ozma_ffi_*`
/// function in this crate and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn ozma_ffi_free_string(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        drop(CString::from_raw(ptr));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_display_ir::scene::{NodeRole, NodeSource, PhysicalNode, PhysicalScene, Rect};

    unsafe fn take_and_free(ptr: *mut c_char) -> serde_json::Value {
        assert!(!ptr.is_null());
        let text = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_string();
        unsafe { ozma_ffi_free_string(ptr) };
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn ffi_null_pointers_are_safe() {
        unsafe {
            ozma_ffi_free_string(std::ptr::null_mut());

            let v1 = take_and_free(ozma_ffi_parse_enrollment_uri(std::ptr::null()));
            assert_eq!(v1["ok"], false);
            assert!(v1["error"].as_str().unwrap().contains("null pointer"));

            let v2 = take_and_free(ozma_ffi_translate_touch(std::ptr::null()));
            assert_eq!(v2["ok"], false);
            assert!(v2["error"].as_str().unwrap().contains("null pointer"));

            let v3 = take_and_free(ozma_ffi_project_display_ir(std::ptr::null()));
            assert_eq!(v3["ok"], false);
            assert!(v3["error"].as_str().unwrap().contains("null pointer"));

            let v4 = take_and_free(ozma_ffi_send_input_events(1, std::ptr::null()));
            assert_eq!(v4["ok"], false);
            assert!(v4["error"].as_str().unwrap().contains("null pointer"));
        }
    }

    #[test]
    fn ffi_session_handle_errors_are_typed() {
        unsafe {
            let snap = take_and_free(ozma_ffi_session_snapshot(999_999));
            assert_eq!(snap["ok"], false);
            assert!(snap["error"].as_str().unwrap().contains("unknown session"));

            let disc = take_and_free(ozma_ffi_disconnect_session(999_999));
            assert_eq!(disc["ok"], true);
            assert_eq!(disc["data"], false);

            let events = CString::new(r#"[{"type":"release_all"}]"#).unwrap();
            let sent = take_and_free(ozma_ffi_send_input_events(999_999, events.as_ptr()));
            assert_eq!(sent["ok"], false);
            assert!(sent["error"].as_str().unwrap().contains("unknown session"));
        }
    }

    #[test]
    fn ffi_enrollment_roundtrip() {
        let fp = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let uri = CString::new(format!(
            "ozma-enroll://v1/tok_1234567890/{fp}/ctrl.ozma.local:8443"
        ))
        .unwrap();

        let val = unsafe { take_and_free(ozma_ffi_parse_enrollment_uri(uri.as_ptr())) };
        assert_eq!(val["ok"], true);
        assert_eq!(val["data"]["host"], "ctrl.ozma.local");
        assert_eq!(val["data"]["port"], 8443);
    }

    #[test]
    fn ffi_rejects_oversized_c_strings() {
        let input = CString::new("x".repeat(MAX_FFI_INPUT_BYTES + 1)).unwrap();
        let value = unsafe { take_and_free(ozma_ffi_parse_enrollment_uri(input.as_ptr())) };
        assert_eq!(value["ok"], false);
        assert!(value["error"].as_str().unwrap().contains("byte limit"));
    }

    #[test]
    fn ffi_translate_touch_roundtrip() {
        let req = CString::new(
            r#"{
                "mode": "direct_touch",
                "target_width": 1920,
                "target_height": 1080,
                "display_id": "disp-1",
                "event": {
                    "action": "down",
                    "x": 0.5,
                    "y": 0.5
                }
            }"#,
        )
        .unwrap();

        let val = unsafe { take_and_free(ozma_ffi_translate_touch(req.as_ptr())) };
        assert_eq!(val["ok"], true);
        let events = val["data"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["type"], "pointer_absolute");
        assert_eq!(events[0]["data"]["x"], 960);
        assert_eq!(events[0]["data"]["y"], 540);
        assert_eq!(events[1]["type"], "button");
    }

    #[test]
    fn ffi_project_display_ir_roundtrip() {
        let scene = PhysicalScene::new(
            Rect::new(0, 0, 800, 600),
            vec![PhysicalNode::leaf(
                "n1",
                Rect::new(10, 20, 100, 40),
                NodeRole::Button,
                NodeSource::Accessibility,
            )
            .with_label("Connect")],
        );
        let scene_json = CString::new(serde_json::to_string(&scene).unwrap()).unwrap();

        let val = unsafe { take_and_free(ozma_ffi_project_display_ir(scene_json.as_ptr())) };
        assert_eq!(val["ok"], true);
        assert_eq!(val["data"]["node_count"], 1);
        assert_eq!(val["data"]["nodes"][0]["id"], "n1");
        assert_eq!(val["data"]["nodes"][0]["role"], "button");
    }
}
