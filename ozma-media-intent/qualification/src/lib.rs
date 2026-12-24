// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Isolated media I2/I5 qualification adapter over the pinned SDK verifier.
//!
//! The SDK verifier is included byte-for-byte from
//! `qualification/sdk/interface_intent.rs` without modification. This crate
//! compiles the real media declarations, feeds authored media state to the SDK
//! `verify` / `resolve_candidates` functions, executes the I5 readiness
//! vectors natively and in WebAssembly, and exposes a conservative media
//! adapter that refuses unsupported mandatory predicates rather than ignoring
//! them.
//!
//! No runtime media output, encoder identity discovery, destination discovery
//! or live host authority is claimed here.

pub mod adapter;
pub mod owner;

/// Pinned SDK I2 verifier module, included unchanged (MIT; see PROVENANCE.md).
#[allow(dead_code, unused_imports)]
#[path = "../sdk/interface_intent.rs"]
pub mod sdk_interface_intent;

mod sdk {
    pub use crate::sdk_interface_intent as interface_intent;
}

use serde_json::Value;
use std::sync::Mutex;

pub const SDK_COMMIT: &str = "ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144";
pub const SDK_BLOB: &str = "72226f07e7bf1b7bdb32393dd481de8127b452bc";
pub const SDK_INTERFACE_INTENT_SHA256: &str =
    "93009c1484eaaac9c541c220691d8c0738b0e4e9c193038c0e0c3acfc74f7b63";
pub const I5_VECTORS_SHA256: &str =
    "741fafa02588be6f79161df77ce0923e4d8ae8a27426756ba6db60fc1afe014a";

pub(crate) const MEDIA_APPLICATION_IR_JSON: &str =
    include_str!("../../spec/media-application-ir.json");
pub(crate) const MEDIA_INTERFACE_INTENT_JSON: &str =
    include_str!("../../spec/media-interface-intent.json");
pub(crate) const MEDIA_PREDICATE_VOCABULARY_JSON: &str =
    include_str!("../../spec/media-predicate-vocabulary.json");

/// Authoritative I5 readiness corpus from the repository docs, embedded
/// directly rather than duplicated inside the qualification crate.
pub const AUTHORITATIVE_I5_VECTORS_JSON: &str =
    include_str!("../../../docs/media-migration/i5-readiness-vectors.json");

/// Machine-readable result envelope returned by the native and WASM runners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub ok: bool,
    pub cases: usize,
    pub errors: Vec<String>,
}

impl RunOutcome {
    pub fn to_json(&self) -> String {
        let value = serde_json::json!({
            "ok": self.ok,
            "cases": self.cases,
            "errors": self.errors,
            "sdk_commit": SDK_COMMIT,
            "sdk_blob": SDK_BLOB,
            "sdk_sha256": SDK_INTERFACE_INTENT_SHA256,
            "vectors_sha256": I5_VECTORS_SHA256,
        });
        value.to_string()
    }
}

/// Run the I5 readiness-vector corpus (owner trace model).
pub fn run_owner_trace(input: &str) -> RunOutcome {
    match serde_json::from_str::<Value>(input) {
        Ok(document) => match owner::run_owner_cases(&document) {
            Ok(cases) => RunOutcome {
                ok: true,
                cases,
                errors: Vec::new(),
            },
            Err(errors) => RunOutcome {
                ok: false,
                cases: 0,
                errors,
            },
        },
        Err(error) => RunOutcome {
            ok: false,
            cases: 0,
            errors: vec![format!("invalid JSON input: {error}")],
        },
    }
}

/// Run the embedded authoritative I5 readiness corpus directly.
pub fn run_authoritative_owner_trace() -> RunOutcome {
    run_owner_trace(AUTHORITATIVE_I5_VECTORS_JSON)
}

/// Run adapter trace cases (`evaluate` / `resolve` / owner-state transitions).
pub fn run_adapter_trace(input: &str) -> RunOutcome {
    match serde_json::from_str::<Value>(input) {
        Ok(document) => match adapter::run_adapter_cases(&document) {
            Ok(cases) => RunOutcome {
                ok: true,
                cases,
                errors: Vec::new(),
            },
            Err(errors) => RunOutcome {
                ok: false,
                cases: 0,
                errors,
            },
        },
        Err(error) => RunOutcome {
            ok: false,
            cases: 0,
            errors: vec![format!("invalid JSON input: {error}")],
        },
    }
}

// The WASM raw ABI passes an input byte slice from linear memory and returns a
// code. To keep the ABI dependency-free and deterministic, the qualification
// wasm exposes two fixed entry points that run the pinned corpus embedded at
// build time and write the JSON envelope into an output buffer allocated from
// the caller.

static INPUT_SLOT: Mutex<String> = Mutex::new(String::new());
static INPUT_BUFFER: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static OUTPUT_SLOT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Raw ABI: allocate `len` bytes in linear memory for the caller to fill
/// before invoking `qual_set_input`. Returns the buffer pointer.
#[no_mangle]
pub extern "C" fn qual_input_reserve(len: u32) -> *mut u8 {
    let mut buffer = INPUT_BUFFER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    buffer.clear();
    buffer.resize(len as usize, 0);
    buffer.as_mut_ptr()
}

fn run_and_store(run: fn(&str) -> RunOutcome) -> u32 {
    let input = INPUT_SLOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let outcome = run(&input);
    let json = outcome.to_json();
    let bytes = json.into_bytes();
    let len = bytes.len() as u32;
    *OUTPUT_SLOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = bytes;
    len
}

/// Raw ABI: copy `len` input bytes into the process-local input slot.
/// Returns the number of bytes accepted.
#[no_mangle]
pub extern "C" fn qual_set_input(ptr: *const u8, len: u32) -> u32 {
    if ptr.is_null() {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let Ok(text) = std::str::from_utf8(slice) else {
        return 0;
    };
    *INPUT_SLOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = text.to_owned();
    len
}

/// Raw ABI: run the owner-vector corpus over the stored input.
/// Returns the output byte length.
#[no_mangle]
pub extern "C" fn qual_run_owner() -> u32 {
    run_and_store(run_owner_trace)
}

/// Raw ABI: run the authoritative repository I5 corpus embedded at build time.
/// Returns the output byte length.
#[no_mangle]
pub extern "C" fn qual_run_owner_authoritative() -> u32 {
    let outcome = run_authoritative_owner_trace();
    let json = outcome.to_json();
    let bytes = json.into_bytes();
    let len = bytes.len() as u32;
    *OUTPUT_SLOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = bytes;
    len
}

/// Raw ABI: run the adapter trace over the stored input.
/// Returns the output byte length.
#[no_mangle]
pub extern "C" fn qual_run_adapter() -> u32 {
    run_and_store(run_adapter_trace)
}

/// Raw ABI: pointer to the last JSON result in linear memory.
#[no_mangle]
pub extern "C" fn qual_result_ptr() -> *const u8 {
    OUTPUT_SLOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ptr()
}
