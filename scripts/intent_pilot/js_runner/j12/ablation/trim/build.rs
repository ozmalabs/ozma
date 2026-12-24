fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Keep the addon mapped while the embedding runtime is alive. The addon
    // only exposes explicit malloc_trim/mallinfo2 and glibc info calls; it
    // never runs automatically at load or exit.
    println!("cargo:rustc-link-arg=-Wl,-z,nodelete");
}
