fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Keep the addon mapped until process exit: Node can release its addon
    // dlopen reference during worker-isolate teardown before V8 disposes a
    // live external string resource and invokes its finalizer.
    println!("cargo:rustc-link-arg=-Wl,-z,nodelete");
}
