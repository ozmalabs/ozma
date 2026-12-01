use std::collections::HashSet;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use ozma_component::{
    sha256_hex, ComponentContext, ComponentDependency, ComponentDriver, ComponentError,
    ComponentManifest, ComponentOrigin, ComponentRegistry, DynamicLibraryDriver, OzmaComponentV1,
    ThirdPartyPolicy, CORE_ABI_VERSION,
};
use serde_json::json;

struct MockDriver {
    version: String,
    fail_init: bool,
    fail_health: bool,
    init_count: Arc<AtomicUsize>,
    shutdown_count: Arc<AtomicUsize>,
}

impl MockDriver {
    fn new(version: &str) -> Self {
        Self {
            version: version.to_string(),
            fail_init: false,
            fail_health: false,
            init_count: Arc::new(AtomicUsize::new(0)),
            shutdown_count: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl ComponentDriver for MockDriver {
    fn init(&mut self, ctx: &ComponentContext) -> Result<(), ComponentError> {
        if self.fail_init {
            return Err(ComponentError::InitFailed {
                id: ctx.component_id.clone(),
                reason: "simulated init failure".to_string(),
            });
        }
        self.init_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn invoke(
        &self,
        capability: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, ComponentError> {
        Ok(json!({
            "version": self.version,
            "capability": capability,
            "payload": payload,
        }))
    }

    fn health_check(&self) -> Result<(), ComponentError> {
        if self.fail_health {
            return Err(ComponentError::HealthCheckFailed {
                id: "mock".to_string(),
                reason: "simulated health check failure".to_string(),
            });
        }
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), ComponentError> {
        self.shutdown_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn in_tree_manifest(id: &str, version: &str, capabilities: &[&str]) -> ComponentManifest {
    ComponentManifest {
        id: id.to_string(),
        version: semver::Version::parse(version).unwrap(),
        core_abi: CORE_ABI_VERSION,
        core_version_req: semver::VersionReq::parse("^0.1.0").unwrap(),
        origin: ComponentOrigin::InTree,
        capabilities: capabilities.iter().map(|s| (*s).to_string()).collect(),
        requires: Vec::new(),
        sha256: None,
        entrypoint: "ozma_component_v1".to_string(),
    }
}

#[test]
fn load_invoke_lsmod_and_modinfo() {
    let mut registry = ComponentRegistry::new();
    let manifest = in_tree_manifest("audio.dsp", "1.0.0", &["dsp.normalize", "dsp.gain"]);
    let driver = MockDriver::new("1.0.0");
    let init_count = Arc::clone(&driver.init_count);

    registry
        .load(manifest.clone(), Box::new(driver), None)
        .expect("component should load");
    assert_eq!(init_count.load(Ordering::SeqCst), 1);

    let listed = registry.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].manifest.id, "audio.dsp");
    assert_eq!(listed[0].refcount, 0);

    let info = registry.inspect("audio.dsp").expect("modinfo should exist");
    assert_eq!(info.manifest, manifest);

    let resp = registry
        .invoke("audio.dsp", "dsp.normalize", json!({"peak": -3}))
        .expect("declared capability should invoke");
    assert_eq!(resp["version"], "1.0.0");
    assert_eq!(resp["capability"], "dsp.normalize");
    assert_eq!(resp["payload"]["peak"], -3);

    let err = registry
        .invoke("audio.dsp", "dsp.undeclared", json!({}))
        .unwrap_err();
    assert!(matches!(err, ComponentError::CapabilityNotSupported { .. }));
}

#[test]
fn hot_update_swaps_version_without_restarting_core() {
    let mut registry = ComponentRegistry::new();

    let v1_driver = MockDriver::new("1.0.0");
    let v1_shutdowns = Arc::clone(&v1_driver.shutdown_count);
    registry
        .load(
            in_tree_manifest("video.scaler", "1.0.0", &["video.scale"]),
            Box::new(v1_driver),
            None,
        )
        .unwrap();

    // Load a dependent so we can verify refcount is preserved across hot-update.
    let mut consumer = in_tree_manifest("video.pipeline", "1.0.0", &["pipeline.run"]);
    consumer.requires.push(ComponentDependency {
        id: "video.scaler".to_string(),
        version_req: semver::VersionReq::parse("^1.0.0").unwrap(),
    });
    registry
        .load(consumer, Box::new(MockDriver::new("1.0.0")), None)
        .unwrap();
    assert_eq!(registry.inspect("video.scaler").unwrap().refcount, 1);

    // Hot-update 1.0.0 -> 1.1.0.
    let v11_driver = MockDriver::new("1.1.0");
    registry
        .update(
            "video.scaler",
            in_tree_manifest("video.scaler", "1.1.0", &["video.scale"]),
            Box::new(v11_driver),
            None,
        )
        .expect("hot-update 1.0.0 -> 1.1.0 should succeed");

    assert_eq!(v1_shutdowns.load(Ordering::SeqCst), 1);
    let info = registry.inspect("video.scaler").unwrap();
    assert_eq!(info.manifest.version, semver::Version::new(1, 1, 0));
    assert_eq!(info.refcount, 1);

    let resp = registry
        .invoke("video.scaler", "video.scale", json!({"w": 1920}))
        .unwrap();
    assert_eq!(resp["version"], "1.1.0");
}

#[test]
fn failed_update_rolls_back_automatically_to_previous_version() {
    let mut registry = ComponentRegistry::new();

    registry
        .load(
            in_tree_manifest("input.filter", "1.1.0", &["input.filter"]),
            Box::new(MockDriver::new("1.1.0")),
            None,
        )
        .unwrap();

    // Case 1: 1.2.0 fails during init -> stays on 1.1.0.
    let mut bad_init = MockDriver::new("1.2.0");
    bad_init.fail_init = true;
    let err = registry
        .update(
            "input.filter",
            in_tree_manifest("input.filter", "1.2.0", &["input.filter"]),
            Box::new(bad_init),
            None,
        )
        .unwrap_err();
    assert!(matches!(err, ComponentError::InitFailed { .. }));
    assert_eq!(
        registry.inspect("input.filter").unwrap().manifest.version,
        semver::Version::new(1, 1, 0)
    );

    // Case 2: 1.2.0 passes init but fails health_check -> new driver shuts down and 1.1.0 stays active.
    let mut bad_health = MockDriver::new("1.2.0");
    bad_health.fail_health = true;
    let bad_health_shutdowns = Arc::clone(&bad_health.shutdown_count);

    let err = registry
        .update(
            "input.filter",
            in_tree_manifest("input.filter", "1.2.0", &["input.filter"]),
            Box::new(bad_health),
            None,
        )
        .unwrap_err();
    assert!(matches!(err, ComponentError::HealthCheckFailed { .. }));
    assert_eq!(bad_health_shutdowns.load(Ordering::SeqCst), 1);

    let active = registry.inspect("input.filter").unwrap();
    assert_eq!(active.manifest.version, semver::Version::new(1, 1, 0));

    let resp = registry
        .invoke("input.filter", "input.filter", json!({"key": "Enter"}))
        .unwrap();
    assert_eq!(resp["version"], "1.1.0");
}

#[test]
fn rejects_incompatible_core_abi_and_core_version() {
    let mut registry = ComponentRegistry::new();

    let mut bad_abi = in_tree_manifest("bad.abi", "1.0.0", &["noop"]);
    bad_abi.core_abi = CORE_ABI_VERSION + 1;
    let err = registry
        .load(bad_abi, Box::new(MockDriver::new("1.0.0")), None)
        .unwrap_err();
    assert!(matches!(
        err,
        ComponentError::AbiMismatch {
            expected: CORE_ABI_VERSION,
            ..
        }
    ));

    let mut bad_core_ver = in_tree_manifest("bad.core", "1.0.0", &["noop"]);
    bad_core_ver.core_version_req = semver::VersionReq::parse(">=99.0.0").unwrap();
    let err = registry
        .load(bad_core_ver, Box::new(MockDriver::new("1.0.0")), None)
        .unwrap_err();
    assert!(matches!(
        err,
        ComponentError::CoreVersionIncompatible { .. }
    ));
}

#[test]
fn third_party_policy_enforces_enablement_sha256_and_capability_allowlist() {
    let artifact = b"compiled-third-party-plugin-binary";
    let digest = sha256_hex(artifact);

    let mut manifest = ComponentManifest {
        id: "vendor.codec".to_string(),
        version: semver::Version::new(1, 0, 0),
        core_abi: CORE_ABI_VERSION,
        core_version_req: semver::VersionReq::parse("^0.1.0").unwrap(),
        origin: ComponentOrigin::ThirdParty {
            publisher: "Acme Media".to_string(),
            verified: true,
        },
        capabilities: vec!["codec.decode".to_string()],
        requires: Vec::new(),
        sha256: Some(digest),
        entrypoint: "ozma_component_v1".to_string(),
    };

    // Default policy rejects third-party components.
    let mut registry = ComponentRegistry::new();
    let err = registry
        .load(
            manifest.clone(),
            Box::new(MockDriver::new("1.0.0")),
            Some(artifact),
        )
        .unwrap_err();
    assert!(matches!(err, ComponentError::ThirdPartyDisabled { .. }));

    // Enable third-party with SHA-256 required and capability allowlist.
    let mut allowed = HashSet::new();
    allowed.insert("codec.decode".to_string());
    registry.set_policy(ThirdPartyPolicy {
        allow_third_party: true,
        require_sha256_for_third_party: true,
        allowed_capabilities: Some(allowed),
    });

    // Wrong SHA-256 is rejected.
    let err = registry
        .load(
            manifest.clone(),
            Box::new(MockDriver::new("1.0.0")),
            Some(b"tampered-bytes"),
        )
        .unwrap_err();
    assert!(matches!(err, ComponentError::Sha256Mismatch { .. }));

    // Disallowed capability is rejected.
    let mut bad_cap_manifest = manifest.clone();
    bad_cap_manifest
        .capabilities
        .push("kernel.raw_io".to_string());
    let err = registry
        .load(
            bad_cap_manifest,
            Box::new(MockDriver::new("1.0.0")),
            Some(artifact),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        ComponentError::CapabilityDisallowed { capability, .. } if capability == "kernel.raw_io"
    ));

    // Missing SHA-256 when required is rejected.
    let mut no_sha = manifest.clone();
    no_sha.sha256 = None;
    let err = registry
        .load(no_sha, Box::new(MockDriver::new("1.0.0")), Some(artifact))
        .unwrap_err();
    assert!(matches!(err, ComponentError::Sha256Required { .. }));

    // Valid third-party component loads and executes.
    manifest.sha256 = Some(sha256_hex(artifact));
    registry
        .load(manifest, Box::new(MockDriver::new("1.0.0")), Some(artifact))
        .expect("valid third-party component should load");
}

#[test]
fn dependency_refcounting_blocks_rmmod_until_dependents_unload() {
    let mut registry = ComponentRegistry::new();

    registry
        .load(
            in_tree_manifest("core.bus", "1.2.0", &["bus.send"]),
            Box::new(MockDriver::new("1.2.0")),
            None,
        )
        .unwrap();

    let mut usb = in_tree_manifest("usb.gadget", "1.0.0", &["usb.attach"]);
    usb.requires.push(ComponentDependency {
        id: "core.bus".to_string(),
        version_req: semver::VersionReq::parse("^1.0.0").unwrap(),
    });
    registry
        .load(usb, Box::new(MockDriver::new("1.0.0")), None)
        .unwrap();

    assert_eq!(registry.inspect("core.bus").unwrap().refcount, 1);

    // Unloading core.bus while usb.gadget is loaded must fail with InUse.
    let err = registry.unload("core.bus").unwrap_err();
    assert!(matches!(
        err,
        ComponentError::InUse { ref id, refcount: 1 } if id == "core.bus"
    ));

    // Unloading dependent decrements refcount to 0, allowing core.bus to unload.
    registry.unload("usb.gadget").unwrap();
    assert_eq!(registry.inspect("core.bus").unwrap().refcount, 0);

    registry.unload("core.bus").unwrap();
    assert!(registry.list().is_empty());
}

struct CAbiTestState {
    initialized: AtomicBool,
    shut_down: AtomicBool,
}

unsafe extern "C" fn cabi_init(state: *mut c_void, _ctx_json: *const c_char) -> i32 {
    let st = &*(state as *const CAbiTestState);
    st.initialized.store(true, Ordering::SeqCst);
    0
}

unsafe extern "C" fn cabi_invoke(
    state: *mut c_void,
    capability: *const c_char,
    payload_json: *const c_char,
    out_json: *mut *mut c_char,
) -> i32 {
    let st = &*(state as *const CAbiTestState);
    if !st.initialized.load(Ordering::SeqCst) {
        return 1;
    }
    let cap = CStr::from_ptr(capability).to_str().unwrap_or("");
    let payload = CStr::from_ptr(payload_json).to_str().unwrap_or("{}");
    let reply = format!(r#"{{"c_abi":true,"capability":"{cap}","echo":{payload}}}"#);
    let cstring = CString::new(reply).unwrap();
    *out_json = cstring.into_raw();
    0
}

unsafe extern "C" fn cabi_health(state: *mut c_void) -> i32 {
    let st = &*(state as *const CAbiTestState);
    if st.initialized.load(Ordering::SeqCst) && !st.shut_down.load(Ordering::SeqCst) {
        0
    } else {
        1
    }
}

unsafe extern "C" fn cabi_shutdown(state: *mut c_void) -> i32 {
    let st = &*(state as *const CAbiTestState);
    st.shut_down.store(true, Ordering::SeqCst);
    0
}

unsafe extern "C" fn cabi_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
}

#[test]
fn c_abi_descriptor_driver_roundtrip() {
    let state = Box::new(CAbiTestState {
        initialized: AtomicBool::new(false),
        shut_down: AtomicBool::new(false),
    });
    let state_ptr = Box::into_raw(state);

    let descriptor = OzmaComponentV1 {
        abi_version: CORE_ABI_VERSION,
        state: state_ptr as *mut c_void,
        init: Some(cabi_init),
        invoke: Some(cabi_invoke),
        health_check: Some(cabi_health),
        shutdown: Some(cabi_shutdown),
        free_string: Some(cabi_free_string),
    };

    let driver = DynamicLibraryDriver::from_descriptor("cabi.plugin", descriptor, None)
        .expect("matching ABI descriptor should construct driver");

    let mut registry = ComponentRegistry::new();
    registry
        .load(
            in_tree_manifest("cabi.plugin", "1.0.0", &["plugin.echo"]),
            Box::new(driver),
            None,
        )
        .expect("C-ABI component should load");

    registry.health_check("cabi.plugin").unwrap();
    let out = registry
        .invoke("cabi.plugin", "plugin.echo", json!({"msg": "hello"}))
        .unwrap();
    assert_eq!(out["c_abi"], true);
    assert_eq!(out["capability"], "plugin.echo");
    assert_eq!(out["echo"]["msg"], "hello");

    registry.unload("cabi.plugin").unwrap();

    // Reclaim boxed test state after driver shutdown.
    let reclaimed = unsafe { Box::from_raw(state_ptr) };
    assert!(reclaimed.shut_down.load(Ordering::SeqCst));
}
