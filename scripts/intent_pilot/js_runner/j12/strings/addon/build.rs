fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Keep the shared object mapped for the lifetime of the embedding process.
    // V8 can dispose an external-string resource during worker-isolate teardown
    // after Node has released its addon dlopen reference; unloading the addon
    // first would leave a dangling finalizer callback.
    println!("cargo:rustc-link-arg=-Wl,-z,nodelete");
}
