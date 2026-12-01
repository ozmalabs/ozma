use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;
use std::ptr;

use libloading::Library;

use crate::registry::{ComponentContext, ComponentDriver, ComponentError};
use crate::CORE_ABI_VERSION;

/// Default exported C symbol name for Ozma v1 dynamic component libraries.
pub const DEFAULT_ENTRYPOINT: &str = "ozma_component_v1";

/// C-ABI v1 descriptor returned by a dynamic component's entrypoint function.
///
/// All function pointers must return `0` on success and non-zero on failure.
/// When `invoke` allocates an output JSON C-string into `*out_json`, `free_string`
/// must be provided so the host can release it after copying.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct OzmaComponentV1 {
    pub abi_version: u32,
    pub state: *mut c_void,
    pub init: Option<unsafe extern "C" fn(state: *mut c_void, ctx_json: *const c_char) -> i32>,
    pub invoke: Option<
        unsafe extern "C" fn(
            state: *mut c_void,
            capability: *const c_char,
            payload_json: *const c_char,
            out_json: *mut *mut c_char,
        ) -> i32,
    >,
    pub health_check: Option<unsafe extern "C" fn(state: *mut c_void) -> i32>,
    pub shutdown: Option<unsafe extern "C" fn(state: *mut c_void) -> i32>,
    pub free_string: Option<unsafe extern "C" fn(ptr: *mut c_char)>,
}

/// Entrypoint function signature exported by dynamic component shared libraries.
pub type OzmaComponentEntryFn = unsafe extern "C" fn() -> OzmaComponentV1;

/// `ComponentDriver` backed by a C-ABI `OzmaComponentV1` descriptor and optional `libloading::Library`.
pub struct DynamicLibraryDriver {
    component_id: String,
    descriptor: OzmaComponentV1,
    initialized: bool,
    // Declared last so the shared library stays mapped until after Drop runs shutdown.
    _library: Option<Library>,
}

// SAFETY: The C-ABI contract requires component implementations to be thread-safe for
// concurrent `invoke` and `health_check` calls; lifecycle transitions (`init`, `shutdown`)
// are serialized by `&mut self`.
unsafe impl Send for DynamicLibraryDriver {}
unsafe impl Sync for DynamicLibraryDriver {}

impl DynamicLibraryDriver {
    /// Load a compiled `.so`/`.dylib`/`.dll` component from `path` using `entrypoint`.
    pub fn load(
        component_id: impl Into<String>,
        path: impl AsRef<Path>,
        entrypoint: &str,
    ) -> Result<Self, ComponentError> {
        let component_id = component_id.into();
        let path_ref = path.as_ref();
        let path_display = path_ref.display().to_string();
        let symbol_name = if entrypoint.is_empty() {
            DEFAULT_ENTRYPOINT
        } else {
            entrypoint
        };

        // SAFETY: Loading an external shared library executes its platform constructors.
        // Callers are expected to gate third-party artifacts via SHA-256 and policy checks.
        let library =
            unsafe { Library::new(path_ref) }.map_err(|err| ComponentError::DynamicLoad {
                path: path_display.clone(),
                reason: err.to_string(),
            })?;

        let descriptor = unsafe {
            let entry: libloading::Symbol<'_, OzmaComponentEntryFn> = library
                .get(symbol_name.as_bytes())
                .map_err(|err| ComponentError::DynamicLoad {
                    path: path_display.clone(),
                    reason: format!("missing symbol '{symbol_name}': {err}"),
                })?;
            entry()
        };

        Self::from_descriptor(component_id, descriptor, Some(library))
    }

    /// Wrap an already-constructed `OzmaComponentV1` descriptor (primarily for testing).
    pub fn from_descriptor(
        component_id: impl Into<String>,
        descriptor: OzmaComponentV1,
        library: Option<Library>,
    ) -> Result<Self, ComponentError> {
        let component_id = component_id.into();
        if descriptor.abi_version != CORE_ABI_VERSION {
            return Err(ComponentError::AbiMismatch {
                id: component_id,
                expected: CORE_ABI_VERSION,
                actual: descriptor.abi_version,
            });
        }

        Ok(Self {
            component_id,
            descriptor,
            initialized: false,
            _library: library,
        })
    }
}

impl ComponentDriver for DynamicLibraryDriver {
    fn init(&mut self, ctx: &ComponentContext) -> Result<(), ComponentError> {
        let init_fn = self
            .descriptor
            .init
            .ok_or_else(|| ComponentError::InitFailed {
                id: self.component_id.clone(),
                reason: "C-ABI descriptor missing init function".to_string(),
            })?;

        let ctx_json = serde_json::to_string(ctx).map_err(|err| ComponentError::InitFailed {
            id: self.component_id.clone(),
            reason: format!("failed to serialize context: {err}"),
        })?;
        let ctx_cstr = CString::new(ctx_json).map_err(|err| ComponentError::InitFailed {
            id: self.component_id.clone(),
            reason: format!("context contains interior NUL byte: {err}"),
        })?;

        // SAFETY: `ctx_cstr` is a valid NUL-terminated UTF-8 string for the duration of the call.
        let rc = unsafe { init_fn(self.descriptor.state, ctx_cstr.as_ptr()) };
        if rc != 0 {
            return Err(ComponentError::InitFailed {
                id: self.component_id.clone(),
                reason: format!("C-ABI init returned status {rc}"),
            });
        }

        self.initialized = true;
        Ok(())
    }

    fn invoke(
        &self,
        capability: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, ComponentError> {
        let invoke_fn = self
            .descriptor
            .invoke
            .ok_or_else(|| ComponentError::InvokeFailed {
                id: self.component_id.clone(),
                capability: capability.to_string(),
                reason: "C-ABI descriptor missing invoke function".to_string(),
            })?;

        let cap_cstr = CString::new(capability).map_err(|err| ComponentError::InvokeFailed {
            id: self.component_id.clone(),
            capability: capability.to_string(),
            reason: format!("capability contains interior NUL byte: {err}"),
        })?;
        let payload_cstr =
            CString::new(payload.to_string()).map_err(|err| ComponentError::InvokeFailed {
                id: self.component_id.clone(),
                capability: capability.to_string(),
                reason: format!("payload contains interior NUL byte: {err}"),
            })?;

        let mut out_ptr: *mut c_char = ptr::null_mut();

        // SAFETY: `cap_cstr` and `payload_cstr` are valid NUL-terminated strings and `out_ptr`
        // is a valid stack pointer for the callee to populate.
        let rc = unsafe {
            invoke_fn(
                self.descriptor.state,
                cap_cstr.as_ptr(),
                payload_cstr.as_ptr(),
                &mut out_ptr,
            )
        };

        let parsed = if !out_ptr.is_null() {
            // SAFETY: Callee populated `out_ptr` with a NUL-terminated C string.
            let raw = unsafe { CStr::from_ptr(out_ptr) }
                .to_string_lossy()
                .into_owned();
            if let Some(free_fn) = self.descriptor.free_string {
                // SAFETY: `out_ptr` was allocated by this component and `free_string` releases it.
                unsafe { free_fn(out_ptr) };
            }
            Some(raw)
        } else {
            None
        };

        if rc != 0 {
            return Err(ComponentError::InvokeFailed {
                id: self.component_id.clone(),
                capability: capability.to_string(),
                reason: parsed.unwrap_or_else(|| format!("C-ABI invoke returned status {rc}")),
            });
        }

        match parsed {
            Some(json_str) => {
                serde_json::from_str(&json_str).map_err(|err| ComponentError::InvokeFailed {
                    id: self.component_id.clone(),
                    capability: capability.to_string(),
                    reason: format!("invalid JSON returned by component: {err}"),
                })
            }
            None => Ok(serde_json::Value::Null),
        }
    }

    fn health_check(&self) -> Result<(), ComponentError> {
        let Some(health_fn) = self.descriptor.health_check else {
            return Ok(());
        };

        // SAFETY: `self.descriptor.state` remains valid while the driver is live.
        let rc = unsafe { health_fn(self.descriptor.state) };
        if rc != 0 {
            return Err(ComponentError::HealthCheckFailed {
                id: self.component_id.clone(),
                reason: format!("C-ABI health_check returned status {rc}"),
            });
        }
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), ComponentError> {
        if !self.initialized {
            return Ok(());
        }
        self.initialized = false;

        let Some(shutdown_fn) = self.descriptor.shutdown else {
            return Ok(());
        };

        // SAFETY: `self.descriptor.state` is valid and `shutdown` is called at most once.
        let rc = unsafe { shutdown_fn(self.descriptor.state) };
        if rc != 0 {
            return Err(ComponentError::ShutdownFailed {
                id: self.component_id.clone(),
                reason: format!("C-ABI shutdown returned status {rc}"),
            });
        }
        Ok(())
    }
}

impl Drop for DynamicLibraryDriver {
    fn drop(&mut self) {
        if self.initialized {
            let _ = self.shutdown();
        }
    }
}
